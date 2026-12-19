//! 4-tier x64 symbol resolver (`PDB` > `PE Export` > `Sidecar .zen2sym.json` > `PE .pdata`).

use anyhow::{anyhow, Context};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum SymbolTier {
    Pdb,
    PeExport,
    SidecarMap,
    Pdata,
    #[default]
    Raw,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeFunction {
    pub begin_address: u32,
    pub end_address: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SymbolRange {
    pub rva_start: u32,
    pub rva_end: u32,
    pub name: String,
    pub signature: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportSymbol {
    pub rva_start: u32,
    pub rva_end: u32,
    pub name: String,
    pub ordinal: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleSymbols {
    pub name: String,
    pub base_addr: u64,
    pub size_bytes: u64,
    pub pdb_loaded: bool,
    pub pdb_symbols: Vec<SymbolRange>,
    pub exports: Vec<ExportSymbol>,
    pub pdata: Vec<RuntimeFunction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedSymbol {
    pub module: String,
    pub base_addr: u64,
    pub va: u64,
    pub rva: u32,
    pub fn_start_rva: u32,
    pub fn_end_rva: u32,
    pub name: String,
    pub display_name: String,
    pub signature: String,
    pub file_line: Option<String>,
    pub tier: SymbolTier,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SidecarSymbolEntry {
    pub module: String,
    #[serde(alias = "rvaStart", deserialize_with = "deserialize_rva")]
    pub rva_start: u32,
    #[serde(alias = "rvaEnd", deserialize_with = "deserialize_rva")]
    pub rva_end: u32,
    pub name: String,
    pub signature: Option<String>,
}

/// Parsed x64 PE symbol tables (Tier 2 exports and Tier 4 `.pdata` unwind functions).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedPeSymbols {
    pub image_size: u32,
    pub exports: Vec<ExportSymbol>,
    pub pdata: Vec<RuntimeFunction>,
}

/// Configuration for live 4-tier module symbol population.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolLoadOptions {
    /// Attempt Tier 1 PDB loading via `dbghelp.dll` (local search paths only unless specified).
    pub enable_pdb: bool,
    /// Populate source `file:line` for PDB function entries via `SymGetLineFromAddrW64`.
    pub load_pdb_lines: bool,
    /// Additional local directories (or symbol paths) searched for `.pdb` files.
    pub pdb_search_paths: Vec<PathBuf>,
    /// Automatically probe adjacent `<module>.zen2sym.json` sidecar files.
    pub auto_load_sidecars: bool,
    /// Maximum PDB function symbols retained per module (bounds memory on huge binaries).
    pub max_pdb_symbols_per_module: usize,
}

impl Default for SymbolLoadOptions {
    fn default() -> Self {
        Self {
            enable_pdb: true,
            load_pdb_lines: true,
            pdb_search_paths: Vec::new(),
            auto_load_sidecars: true,
            max_pdb_symbols_per_module: 200_000,
        }
    }
}

/// Outcome of loading Tier 1 PDB symbols for a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdbLoadStatus {
    Loaded { symbol_count: usize },
    NotFound,
    Disabled,
    DbgHelpUnavailable,
    Failed(String),
}

/// Outcome of populating a single module into `TieredSymbolResolver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModuleReport {
    pub name: String,
    pub base_addr: u64,
    pub size_bytes: u64,
    pub pdb_status: PdbLoadStatus,
    pub export_count: usize,
    pub pdata_count: usize,
    pub sidecar_count: usize,
}

/// Aggregate report returned when populating a live process into `TieredSymbolResolver`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessSymbolLoadReport {
    pub pid: u32,
    pub access_denied: bool,
    pub process_not_found: bool,
    pub error: Option<String>,
    pub modules_loaded: usize,
    pub pdb_modules: usize,
    pub export_modules: usize,
    pub pdata_modules: usize,
    pub sidecar_entries: usize,
    pub modules: Vec<LoadedModuleReport>,
}

trait Span {
    fn span(&self) -> (u32, u32);
}

impl Span for SymbolRange {
    fn span(&self) -> (u32, u32) {
        (self.rva_start, self.rva_end)
    }
}

impl Span for ExportSymbol {
    fn span(&self) -> (u32, u32) {
        (self.rva_start, self.rva_end)
    }
}

impl Span for SidecarSymbolEntry {
    fn span(&self) -> (u32, u32) {
        (self.rva_start, self.rva_end)
    }
}

impl Span for RuntimeFunction {
    fn span(&self) -> (u32, u32) {
        (self.begin_address, self.end_address)
    }
}

fn module_key(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn deserialize_rva<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let e = || serde::de::Error::custom("invalid RVA");
    if let Some(n) = v.as_u64() {
        return u32::try_from(n).map_err(|_| e());
    }
    let s = v.as_str().ok_or_else(e)?.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).map_err(|_| e()),
        None => s.parse().map_err(|_| e()),
    }
}

pub fn parse_sidecar_json(json: &str) -> anyhow::Result<Vec<SidecarSymbolEntry>> {
    let mut es: Vec<SidecarSymbolEntry> = serde_json::from_str(json)?;
    es.retain(|e| e.rva_end > e.rva_start && !e.module.trim().is_empty());
    Ok(es)
}

pub trait SymbolResolver: Send + Sync {
    fn resolve(&self, module: &str, rva: u32) -> ResolvedSymbol;
    fn resolve_va(&self, va: u64) -> ResolvedSymbol;
}

#[derive(Debug, Default, Clone)]
pub struct TieredSymbolResolver {
    modules: HashMap<String, RegisteredModule>,
    module_ranges: Vec<(u64, u64, String)>,
    module_max_end: Vec<u64>,
    sidecar: HashMap<String, RangeIndex<SidecarSymbolEntry>>,
}

#[derive(Debug, Clone)]
struct RegisteredModule {
    name: String,
    base_addr: u64,
    size_bytes: u64,
    pdb_loaded: bool,
    pdb_symbols: RangeIndex<SymbolRange>,
    exports: RangeIndex<ExportSymbol>,
    pdata: RangeIndex<RuntimeFunction>,
}

#[derive(Debug, Clone, Default)]
struct RangeIndex<T> {
    entries: Vec<T>,
    // The largest exclusive end at or before each index. This bounds the
    // backwards search when nested ranges overlap and keeps disjoint lookups cheap.
    max_end: Vec<u32>,
}

impl<T: Span> RangeIndex<T> {
    fn new(mut entries: Vec<T>) -> Self {
        entries.retain(|x| x.span().1 > x.span().0);
        entries.sort_by_key(|x| x.span().0);
        let mut end = 0;
        let max_end = entries
            .iter()
            .map(|entry| {
                end = end.max(entry.span().1);
                end
            })
            .collect();
        Self { entries, max_end }
    }

    fn find(&self, rva: u32) -> Option<&T> {
        let i = self.entries.partition_point(|x| x.span().0 <= rva);
        for index in (0..i).rev() {
            if self.max_end[index] <= rva {
                break;
            }
            if rva < self.entries[index].span().1 {
                return Some(&self.entries[index]);
            }
        }
        None
    }
}

#[cfg(windows)]
struct ModuleLoadTarget<'a> {
    name: &'a str,
    path: &'a Path,
    base_addr: u64,
    size_bytes: u64,
}

impl TieredSymbolResolver {
    pub fn new() -> Self {
        Self::default()
    }

    fn rebuild_module_ranges(&mut self) {
        self.module_ranges.clear();
        for (key, module) in &self.modules {
            if module.base_addr > 0 && module.size_bytes > 0 {
                let end = module.base_addr.saturating_add(module.size_bytes);
                self.module_ranges
                    .push((module.base_addr, end, key.clone()));
            }
        }
        self.module_ranges
            .sort_unstable_by_key(|(base, _, _)| *base);
        self.module_max_end.clear();
        self.module_max_end.reserve(self.module_ranges.len());
        let mut max_end = 0u64;
        for &(_, end, _) in &self.module_ranges {
            max_end = max_end.max(end);
            self.module_max_end.push(max_end);
        }
    }

    pub fn register_module(&mut self, m: ModuleSymbols) {
        self.modules.insert(
            module_key(&m.name),
            RegisteredModule {
                name: m.name,
                base_addr: m.base_addr,
                size_bytes: m.size_bytes,
                pdb_loaded: m.pdb_loaded,
                pdb_symbols: RangeIndex::new(m.pdb_symbols),
                exports: RangeIndex::new(m.exports),
                pdata: RangeIndex::new(m.pdata),
            },
        );
        self.rebuild_module_ranges();
    }

    pub fn unload_module(&mut self, name: &str) {
        self.modules.remove(&module_key(name));
        self.rebuild_module_ranges();
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn has_module(&self, name: &str) -> bool {
        self.modules.contains_key(&module_key(name))
    }

    pub fn has_module_at(&self, name: &str, base_addr: u64) -> bool {
        self.modules
            .get(&module_key(name))
            .is_some_and(|m| m.base_addr == base_addr)
    }

    pub fn load_sidecar_json(&mut self, json: &str) -> anyhow::Result<usize> {
        let es = parse_sidecar_json(json)?;
        let n = es.len();
        for e in es {
            self.sidecar
                .entry(module_key(&e.module))
                .or_default()
                .entries
                .push(e);
        }
        for index in self.sidecar.values_mut() {
            let mut entries = std::mem::take(&mut index.entries);
            entries.sort_by(|a, b| {
                (a.rva_start, a.rva_end, &a.name).cmp(&(b.rva_start, b.rva_end, &b.name))
            });
            entries.dedup_by(|a, b| {
                a.rva_start == b.rva_start && a.rva_end == b.rva_end && a.name == b.name
            });
            *index = RangeIndex::new(entries);
        }
        Ok(n)
    }

    pub fn load_sidecar_file(&mut self, path: &Path) -> anyhow::Result<usize> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read sidecar symbol map {}", path.display()))?;
        self.load_sidecar_json(&text)
    }

    pub fn clear_sidecar(&mut self) {
        self.sidecar.clear();
    }

    /// Resolves a slice of live virtual-address instruction pointers (e.g. from ETW
    /// `StackWalk` or IBS bursts) into resolved symbols in order.
    pub fn resolve_stack(&self, ips: &[u64]) -> Vec<ResolvedSymbol> {
        ips.iter().map(|&ip| self.resolve_va(ip)).collect()
    }

    /// Loads available 4-tier symbols (PDB, PE Exports, adjacent `.zen2sym.json`, PE `.pdata`)
    /// for a single on-disk PE module and registers it at `(base_addr, size_bytes)`.
    /// Always registers the module metadata so `resolve_va` falls back to `module+0xoffset`
    /// even when all symbol tiers are unavailable.
    pub fn load_module_from_path(
        &mut self,
        name: &str,
        path: &Path,
        base_addr: u64,
        size_bytes: u64,
        options: &SymbolLoadOptions,
    ) -> LoadedModuleReport {
        #[cfg(windows)]
        let mut session = if options.enable_pdb {
            dbghelp::DbgHelpSession::open(options).ok()
        } else {
            None
        };
        #[cfg(windows)]
        let dbghelp_unavailable = options.enable_pdb && session.is_none();

        #[cfg(windows)]
        {
            self.load_module_with_session(
                ModuleLoadTarget {
                    name,
                    path,
                    base_addr,
                    size_bytes,
                },
                options,
                session.as_mut(),
                dbghelp_unavailable,
            )
        }
        #[cfg(not(windows))]
        {
            self.load_module_no_dbghelp(name, path, base_addr, size_bytes, options)
        }
    }

    /// Registers a dynamically loaded image (e.g. from an ETW `IMAGE_LOAD` event).
    pub fn register_image_load(
        &mut self,
        name: &str,
        path: &Path,
        base_addr: u64,
        size_bytes: u64,
        options: &SymbolLoadOptions,
    ) -> LoadedModuleReport {
        self.load_module_from_path(name, path, base_addr, size_bytes, options)
    }

    fn try_load_adjacent_sidecars(&mut self, path: &Path) -> usize {
        let mut loaded = 0usize;
        let mut candidates = Vec::with_capacity(2);
        if let Some(file_name) = path.file_name() {
            let mut full_sidecar = file_name.to_os_string();
            full_sidecar.push(".zen2sym.json");
            candidates.push(path.with_file_name(full_sidecar));
        }
        if let Some(stem) = path.file_stem() {
            let mut stem_sidecar = stem.to_os_string();
            stem_sidecar.push(".zen2sym.json");
            let candidate = path.with_file_name(stem_sidecar);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        for candidate in candidates {
            if candidate.is_file() {
                if let Ok(count) = self.load_sidecar_file(&candidate) {
                    loaded = loaded.saturating_add(count);
                }
            }
        }
        loaded
    }

    #[cfg(not(windows))]
    fn load_module_no_dbghelp(
        &mut self,
        name: &str,
        path: &Path,
        base_addr: u64,
        size_bytes: u64,
        options: &SymbolLoadOptions,
    ) -> LoadedModuleReport {
        let pe = load_pe_file_symbols(path).unwrap_or_default();
        let effective_size = if size_bytes > 0 {
            size_bytes
        } else {
            u64::from(pe.image_size)
        };
        let export_count = pe.exports.len();
        let pdata_count = pe.pdata.len();
        let sidecar_count = if options.auto_load_sidecars {
            self.try_load_adjacent_sidecars(path)
        } else {
            0
        };
        let pdb_status = if options.enable_pdb {
            PdbLoadStatus::DbgHelpUnavailable
        } else {
            PdbLoadStatus::Disabled
        };
        self.register_module(ModuleSymbols {
            name: name.to_owned(),
            base_addr,
            size_bytes: effective_size,
            pdb_loaded: false,
            pdb_symbols: Vec::new(),
            exports: pe.exports,
            pdata: pe.pdata,
        });
        LoadedModuleReport {
            name: name.to_owned(),
            base_addr,
            size_bytes: effective_size,
            pdb_status,
            export_count,
            pdata_count,
            sidecar_count,
        }
    }

    #[cfg(windows)]
    fn load_module_with_session(
        &mut self,
        target: ModuleLoadTarget<'_>,
        options: &SymbolLoadOptions,
        session: Option<&mut dbghelp::DbgHelpSession>,
        dbghelp_unavailable: bool,
    ) -> LoadedModuleReport {
        let pe = load_pe_file_symbols(target.path).unwrap_or_default();
        let effective_size = if target.size_bytes > 0 {
            target.size_bytes
        } else {
            u64::from(pe.image_size)
        };
        let (pdb_status, pdb_symbols) = if !options.enable_pdb {
            (PdbLoadStatus::Disabled, Vec::new())
        } else if dbghelp_unavailable {
            (PdbLoadStatus::DbgHelpUnavailable, Vec::new())
        } else if let Some(sess) = session {
            sess.load_module_pdb(
                target.name,
                target.path,
                target.base_addr,
                effective_size,
                &pe.pdata,
                options,
            )
        } else {
            (PdbLoadStatus::DbgHelpUnavailable, Vec::new())
        };
        let pdb_loaded = matches!(pdb_status, PdbLoadStatus::Loaded { .. });
        let export_count = pe.exports.len();
        let pdata_count = pe.pdata.len();
        let sidecar_count = if options.auto_load_sidecars {
            self.try_load_adjacent_sidecars(target.path)
        } else {
            0
        };
        self.register_module(ModuleSymbols {
            name: target.name.to_owned(),
            base_addr: target.base_addr,
            size_bytes: effective_size,
            pdb_loaded,
            pdb_symbols,
            exports: pe.exports,
            pdata: pe.pdata,
        });
        LoadedModuleReport {
            name: target.name.to_owned(),
            base_addr: target.base_addr,
            size_bytes: effective_size,
            pdb_status,
            export_count,
            pdata_count,
            sidecar_count,
        }
    }

    /// Populates `self` from an already-enumerated slice of live Windows `LoadedModule`s
    /// using a single serialized RAII `dbghelp` session across all modules.
    #[cfg(windows)]
    pub fn populate_from_loaded_modules(
        &mut self,
        modules: &[crate::win32::modules::LoadedModule],
        options: &SymbolLoadOptions,
    ) -> ProcessSymbolLoadReport {
        let mut report = ProcessSymbolLoadReport::default();
        let mut session = if options.enable_pdb {
            dbghelp::DbgHelpSession::open(options).ok()
        } else {
            None
        };
        let dbghelp_unavailable = options.enable_pdb && session.is_none();

        for module in modules {
            let name = module.image_name();
            if name.is_empty() {
                continue;
            }
            let entry = self.load_module_with_session(
                ModuleLoadTarget {
                    name: &name,
                    path: &module.path,
                    base_addr: module.base_address as u64,
                    size_bytes: u64::from(module.size_bytes),
                },
                options,
                session.as_mut(),
                dbghelp_unavailable,
            );
            report.modules_loaded += 1;
            if matches!(entry.pdb_status, PdbLoadStatus::Loaded { .. }) {
                report.pdb_modules += 1;
            }
            if entry.export_count > 0 {
                report.export_modules += 1;
            }
            if entry.pdata_count > 0 {
                report.pdata_modules += 1;
            }
            report.sidecar_entries = report.sidecar_entries.saturating_add(entry.sidecar_count);
            report.modules.push(entry);
        }
        report
    }

    /// Enumerates loaded PE modules for live Windows `pid` and populates all available
    /// 4-tier symbols. Degrades gracefully on `ERROR_ACCESS_DENIED`, exited processes,
    /// missing PDBs, or missing `dbghelp.dll` without panicking.
    #[cfg(windows)]
    pub fn populate_from_pid(
        &mut self,
        pid: u32,
        options: &SymbolLoadOptions,
    ) -> ProcessSymbolLoadReport {
        use crate::win32::modules::{enumerate_process_modules_graceful, ModuleEnumerationStatus};

        let snapshot = enumerate_process_modules_graceful(pid);
        match snapshot.status {
            ModuleEnumerationStatus::Enumerated => {
                let mut report = self.populate_from_loaded_modules(&snapshot.modules, options);
                report.pid = pid;
                report
            }
            ModuleEnumerationStatus::AccessDenied => ProcessSymbolLoadReport {
                pid,
                access_denied: true,
                error: Some("ERROR_ACCESS_DENIED enumerating process modules".into()),
                ..Default::default()
            },
            ModuleEnumerationStatus::ProcessNotFound => ProcessSymbolLoadReport {
                pid,
                process_not_found: true,
                error: Some("target process not found or exited".into()),
                ..Default::default()
            },
            ModuleEnumerationStatus::Unavailable(msg) => ProcessSymbolLoadReport {
                pid,
                error: Some(msg),
                ..Default::default()
            },
        }
    }

    /// Convenience constructor that creates a new `TieredSymbolResolver` populated from `pid`.
    #[cfg(windows)]
    pub fn from_pid(pid: u32, options: &SymbolLoadOptions) -> (Self, ProcessSymbolLoadReport) {
        let mut resolver = Self::new();
        let report = resolver.populate_from_pid(pid, options);
        (resolver, report)
    }
}

struct ResolvedRange {
    tier: SymbolTier,
    start: u32,
    end: u32,
    name: String,
    display_name: String,
    signature: String,
    file_line: Option<String>,
}

fn resolve_range(
    module_name: &str,
    rva: u32,
    module_symbols: Option<&RegisteredModule>,
    sidecar: Option<&RangeIndex<SidecarSymbolEntry>>,
) -> ResolvedRange {
    use SymbolTier::*;
    let named_range = |tier, start, end, name: String, signature, file_line| ResolvedRange {
        tier,
        start,
        end,
        display_name: name.clone(),
        name,
        signature,
        file_line,
    };
    let pdb_module = module_symbols.filter(|m| m.pdb_loaded);
    if let Some(h) = pdb_module.and_then(|m| m.pdb_symbols.find(rva)) {
        let file_line = h
            .file
            .as_deref()
            .zip(h.line)
            .filter(|(file, line)| !file.is_empty() && *line > 0)
            .map(|(file, line)| format!("{file}:{line}"));
        let signature = h.signature.clone().unwrap_or_else(|| h.name.clone());
        return named_range(
            Pdb,
            h.rva_start,
            h.rva_end,
            h.name.clone(),
            signature,
            file_line,
        );
    }
    if let Some(h) = module_symbols.and_then(|m| m.exports.find(rva)) {
        let ord = h.ordinal.map_or(String::new(), |o| format!(" (ord #{o})"));
        let signature = format!("{module_name}!{}{ord}", h.name);
        return named_range(
            PeExport,
            h.rva_start,
            h.rva_end,
            h.name.clone(),
            signature,
            None,
        );
    }
    if let Some(h) = sidecar.and_then(|s| s.find(rva)) {
        let def = format!("{module_name}!{}", h.name);
        let signature = h.signature.clone().unwrap_or(def);
        return named_range(
            SidecarMap,
            h.rva_start,
            h.rva_end,
            h.name.clone(),
            signature,
            None,
        );
    }
    if let Some(h) = module_symbols.and_then(|m| m.pdata.find(rva)) {
        let (a, b) = (h.begin_address, h.end_address);
        let (tag, full) = (format!("fn_0x{a:X}"), format!("{module_name}!fn_0x{a:X}"));
        let signature = format!("{full} [0x{a:X}..0x{b:X})");
        return ResolvedRange {
            tier: Pdata,
            start: a,
            end: b,
            name: full,
            display_name: tag,
            signature,
            file_line: None,
        };
    }
    let tag = format!("0x{rva:X}");
    let full = format!("{module_name}!{tag}");
    let signature = format!("{module_name}+{tag} (no unwind .pdata)");
    ResolvedRange {
        tier: Raw,
        start: rva,
        end: rva.saturating_add(1),
        name: full,
        display_name: tag,
        signature,
        file_line: None,
    }
}

impl SymbolResolver for TieredSymbolResolver {
    fn resolve(&self, module: &str, rva: u32) -> ResolvedSymbol {
        let (trimmed_module, module_key) = (module.trim(), module_key(module));
        let module_symbols = self.modules.get(&module_key);
        let (module_name, b) =
            module_symbols.map_or((trimmed_module, 0), |m| (m.name.as_str(), m.base_addr));
        let va = if b > 0 { b + u64::from(rva) } else { 0 };
        let sidecar = self.sidecar.get(&module_key);
        let range = resolve_range(module_name, rva, module_symbols, sidecar);
        let key = format!("{module_key}!0x{:X}", range.start);
        ResolvedSymbol {
            module: module_name.into(),
            base_addr: b,
            va,
            rva,
            fn_start_rva: range.start,
            fn_end_rva: range.end,
            name: range.name,
            display_name: range.display_name,
            signature: range.signature,
            file_line: range.file_line,
            tier: range.tier,
            key,
        }
    }

    fn resolve_va(&self, va: u64) -> ResolvedSymbol {
        let idx = self
            .module_ranges
            .partition_point(|(base, _, _)| *base <= va);
        for index in (0..idx).rev() {
            if self.module_max_end[index] <= va {
                break;
            }
            let (base, end, key) = &self.module_ranges[index];
            if va < *end {
                if let Some(m) = self.modules.get(key) {
                    return self.resolve(&m.name, u32::try_from(va - *base).unwrap_or(u32::MAX));
                }
            }
        }
        let t = format!("0x{va:X}");
        ResolvedSymbol {
            module: "unknown".into(),
            va,
            name: t.clone(),
            display_name: t.clone(),
            signature: t.clone(),
            key: format!("unknown!{t}"),
            ..Default::default()
        }
    }
}

// ============================================================================
// Pure Safe Rust x64 PE Export Table (Tier 2) & .pdata (Tier 4) Parser
// ============================================================================

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020b;
const MAX_PE_SECTIONS: usize = 256;
const MAX_PDATA_ENTRIES: usize = 500_000;
const MAX_EXPORT_ENTRIES: usize = 262_144;
const MAX_EXPORT_NAME_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeLayout {
    File,
    Mapped,
}

#[derive(Debug, Clone, Copy)]
struct PeSectionHeader {
    name: [u8; 8],
    virtual_size: u32,
    virtual_address: u32,
    size_of_raw_data: u32,
    pointer_to_raw_data: u32,
}

impl PeSectionHeader {
    fn virtual_end(&self) -> u32 {
        self.virtual_address
            .saturating_add(self.virtual_size.max(self.size_of_raw_data))
    }

    fn is_pdata_name(&self) -> bool {
        &self.name == b".pdata\0\0"
    }
}

trait PeByteSource {
    fn len(&self) -> usize;
    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> anyhow::Result<()>;
}

struct SliceSource<'a>(&'a [u8]);

impl PeByteSource for SliceSource<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
        let end = offset
            .checked_add(out.len())
            .filter(|&end| end <= self.0.len())
            .ok_or_else(|| anyhow!("PE read out of bounds"))?;
        out.copy_from_slice(&self.0[offset..end]);
        Ok(())
    }
}

struct FileSource {
    file: File,
    len: usize,
}

impl FileSource {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let file = File::open(path).with_context(|| format!("open PE {}", path.display()))?;
        let meta = file.metadata()?;
        let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
        Ok(Self { file, len })
    }
}

impl PeByteSource for FileSource {
    fn len(&self) -> usize {
        self.len
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
        let end = offset
            .checked_add(out.len())
            .filter(|&end| end <= self.len)
            .ok_or_else(|| anyhow!("PE file read out of bounds"))?;
        let _ = end;
        self.file.seek(SeekFrom::Start(offset as u64))?;
        self.file.read_exact(out)?;
        Ok(())
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

struct PeHeaders {
    layout: PeLayout,
    image_size: u32,
    headers_size: u32,
    export_dir: (u32, u32),
    exception_dir: (u32, u32),
    sections: Vec<PeSectionHeader>,
}

impl PeHeaders {
    fn rva_to_offset(&self, rva: u32, len: usize, total_len: usize) -> Option<usize> {
        if len == 0 {
            return Some(0);
        }
        match self.layout {
            PeLayout::Mapped => {
                let off = rva as usize;
                off.checked_add(len).filter(|&end| end <= total_len)?;
                Some(off)
            }
            PeLayout::File => {
                if rva < self.headers_size {
                    let off = rva as usize;
                    if off.checked_add(len).is_some_and(|end| end <= total_len) {
                        return Some(off);
                    }
                }
                for s in &self.sections {
                    let span = s.virtual_size.max(s.size_of_raw_data);
                    if rva >= s.virtual_address && rva - s.virtual_address < span {
                        let rel = (rva - s.virtual_address) as usize;
                        if rel.checked_add(len)? > s.size_of_raw_data as usize {
                            return None;
                        }
                        let off = (s.pointer_to_raw_data as usize).checked_add(rel)?;
                        off.checked_add(len).filter(|&end| end <= total_len)?;
                        return Some(off);
                    }
                }
                None
            }
        }
    }

    fn available_from_rva(&self, rva: u32, total_len: usize) -> Option<(usize, usize)> {
        match self.layout {
            PeLayout::Mapped => {
                let off = rva as usize;
                (off < total_len).then_some((off, total_len - off))
            }
            PeLayout::File => {
                for s in &self.sections {
                    let span = s.virtual_size.max(s.size_of_raw_data);
                    if rva >= s.virtual_address && rva - s.virtual_address < span {
                        let rel = (rva - s.virtual_address) as usize;
                        if rel >= s.size_of_raw_data as usize {
                            return None;
                        }
                        let off = (s.pointer_to_raw_data as usize).checked_add(rel)?;
                        if off >= total_len {
                            return None;
                        }
                        let avail = (s.size_of_raw_data as usize - rel).min(total_len - off);
                        return Some((off, avail));
                    }
                }
                None
            }
        }
    }

    fn section_end_for_rva(&self, rva: u32) -> u32 {
        for s in &self.sections {
            let end = s.virtual_end();
            if rva >= s.virtual_address && rva < end {
                return end.min(self.image_size);
            }
        }
        self.image_size
    }
}

fn parse_pe_headers<S: PeByteSource>(src: &mut S, layout: PeLayout) -> anyhow::Result<PeHeaders> {
    let mut dos = [0u8; 64];
    src.read_at(0, &mut dos)?;
    if &dos[0..2] != b"MZ" {
        return Err(anyhow!("missing MZ DOS signature"));
    }
    let e_lfanew = read_u32_le(&dos, 0x3c) as usize;
    if !(64..=1024 * 1024).contains(&e_lfanew) {
        return Err(anyhow!("invalid PE e_lfanew offset"));
    }
    let mut coff = [0u8; 24];
    src.read_at(e_lfanew, &mut coff)?;
    if &coff[0..4] != b"PE\0\0" {
        return Err(anyhow!("missing PE\\0\\0 signature"));
    }
    let machine = read_u16_le(&coff, 4);
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(anyhow!(
            "unsupported PE machine 0x{machine:04X} (x64 required)"
        ));
    }
    let num_sections = read_u16_le(&coff, 6) as usize;
    let opt_size = read_u16_le(&coff, 20) as usize;
    if num_sections == 0 || num_sections > MAX_PE_SECTIONS || !(112..=4096).contains(&opt_size) {
        return Err(anyhow!("invalid PE section or optional header count"));
    }
    let mut opt = vec![0u8; opt_size];
    src.read_at(e_lfanew + 24, &mut opt)?;
    if read_u16_le(&opt, 0) != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return Err(anyhow!("non-PE32+ optional header magic"));
    }
    let image_size = read_u32_le(&opt, 56);
    let headers_size = read_u32_le(&opt, 60);
    let dir_count = (read_u32_le(&opt, 108) as usize).min((opt_size - 112) / 8);
    let dir_at = |idx: usize| -> (u32, u32) {
        if idx < dir_count {
            let off = 112 + idx * 8;
            (read_u32_le(&opt, off), read_u32_le(&opt, off + 4))
        } else {
            (0, 0)
        }
    };
    let export_dir = dir_at(0);
    let exception_dir = dir_at(3);

    let sec_off = e_lfanew + 24 + opt_size;
    let mut sec_raw = vec![0u8; num_sections * 40];
    src.read_at(sec_off, &mut sec_raw)?;
    let mut sections = Vec::with_capacity(num_sections);
    for chunk in sec_raw.chunks_exact(40) {
        let mut name = [0u8; 8];
        name.copy_from_slice(&chunk[0..8]);
        sections.push(PeSectionHeader {
            name,
            virtual_size: read_u32_le(chunk, 8),
            virtual_address: read_u32_le(chunk, 12),
            size_of_raw_data: read_u32_le(chunk, 16),
            pointer_to_raw_data: read_u32_le(chunk, 20),
        });
    }
    Ok(PeHeaders {
        layout,
        image_size,
        headers_size,
        export_dir,
        exception_dir,
        sections,
    })
}

fn parse_pdata<S: PeByteSource>(src: &mut S, hdr: &PeHeaders) -> Vec<RuntimeFunction> {
    let (rva, size) = if hdr.exception_dir.0 != 0 && hdr.exception_dir.1 >= 12 {
        hdr.exception_dir
    } else if let Some(sec) = hdr.sections.iter().find(|s| s.is_pdata_name()) {
        (
            sec.virtual_address,
            sec.virtual_size.min(sec.size_of_raw_data),
        )
    } else {
        return Vec::new();
    };
    let Some((off, avail)) = hdr.available_from_rva(rva, src.len()) else {
        return Vec::new();
    };
    let capped_bytes = (size as usize).min(avail).min(MAX_PDATA_ENTRIES * 12);
    let usable_bytes = capped_bytes - (capped_bytes % 12);
    if usable_bytes == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; usable_bytes];
    if src.read_at(off, &mut buf).is_err() {
        return Vec::new();
    }
    let mut pdata = Vec::with_capacity(usable_bytes / 12);
    for chunk in buf.chunks_exact(12) {
        let begin_address = read_u32_le(chunk, 0);
        let end_address = read_u32_le(chunk, 4);
        if begin_address > 0 && end_address > begin_address {
            pdata.push(RuntimeFunction {
                begin_address,
                end_address,
            });
        }
    }
    pdata.sort_unstable_by_key(|f| (f.begin_address, f.end_address));
    pdata
}

fn read_cstr_at_rva<S: PeByteSource>(
    src: &mut S,
    hdr: &PeHeaders,
    rva: u32,
    export_blob: Option<(u32, &[u8])>,
) -> Option<String> {
    if let Some((blob_rva, blob)) = export_blob {
        if rva >= blob_rva {
            let rel = (rva - blob_rva) as usize;
            if rel < blob.len() {
                let slice = &blob[rel..blob.len().min(rel + MAX_EXPORT_NAME_BYTES)];
                if let Some(nul) = slice.iter().position(|&b| b == 0) {
                    if nul > 0 {
                        return Some(String::from_utf8_lossy(&slice[..nul]).into_owned());
                    }
                    return None;
                }
            }
        }
    }
    let (off, avail) = hdr.available_from_rva(rva, src.len())?;
    let to_read = avail.min(MAX_EXPORT_NAME_BYTES);
    if to_read == 0 {
        return None;
    }
    let mut buf = vec![0u8; to_read];
    src.read_at(off, &mut buf).ok()?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    (end > 0).then(|| String::from_utf8_lossy(&buf[..end]).into_owned())
}

fn parse_exports<S: PeByteSource>(
    src: &mut S,
    hdr: &PeHeaders,
    sorted_pdata: &[RuntimeFunction],
) -> Vec<ExportSymbol> {
    let (export_rva, export_size) = hdr.export_dir;
    if export_rva == 0 || export_size < 40 {
        return Vec::new();
    }
    let Some(dir_off) = hdr.rva_to_offset(export_rva, 40, src.len()) else {
        return Vec::new();
    };
    let mut dir = [0u8; 40];
    if src.read_at(dir_off, &mut dir).is_err() {
        return Vec::new();
    }
    let ordinal_base = read_u32_le(&dir, 16);
    let num_functions = (read_u32_le(&dir, 20) as usize).min(MAX_EXPORT_ENTRIES);
    let num_names = (read_u32_le(&dir, 24) as usize).min(MAX_EXPORT_ENTRIES);
    let addr_of_functions = read_u32_le(&dir, 28);
    let addr_of_names = read_u32_le(&dir, 32);
    let addr_of_name_ordinals = read_u32_le(&dir, 36);
    if num_functions == 0 || num_names == 0 {
        return Vec::new();
    }
    let (Some(fn_off), Some(name_off), Some(ord_off)) = (
        hdr.rva_to_offset(addr_of_functions, num_functions * 4, src.len()),
        hdr.rva_to_offset(addr_of_names, num_names * 4, src.len()),
        hdr.rva_to_offset(addr_of_name_ordinals, num_names * 2, src.len()),
    ) else {
        return Vec::new();
    };

    let mut fn_buf = vec![0u8; num_functions * 4];
    let mut name_buf = vec![0u8; num_names * 4];
    let mut ord_buf = vec![0u8; num_names * 2];
    if src.read_at(fn_off, &mut fn_buf).is_err()
        || src.read_at(name_off, &mut name_buf).is_err()
        || src.read_at(ord_off, &mut ord_buf).is_err()
    {
        return Vec::new();
    }

    // Read the export directory region in one buffered read so name lookups avoid per-symbol syscalls.
    let export_blob_buf = hdr
        .available_from_rva(export_rva, src.len())
        .and_then(|(off, avail)| {
            let len = (export_size as usize).min(avail).min(16 * 1024 * 1024);
            let mut blob = vec![0u8; len];
            src.read_at(off, &mut blob).ok().map(|()| blob)
        });
    let export_blob = export_blob_buf.as_deref().map(|b| (export_rva, b));

    let export_end = export_rva.saturating_add(export_size);
    let mut raw_exports: Vec<(u32, u16, String)> = Vec::with_capacity(num_names);
    for i in 0..num_names {
        let ord_idx = read_u16_le(&ord_buf, i * 2) as usize;
        if ord_idx >= num_functions {
            continue;
        }
        let func_rva = read_u32_le(&fn_buf, ord_idx * 4);
        if func_rva == 0 || (func_rva >= export_rva && func_rva < export_end) {
            // Skip zero entries and forwarded exports (e.g. NTDLL.RtlAllocateHeap).
            continue;
        }
        let name_rva = read_u32_le(&name_buf, i * 4);
        let Some(name) = read_cstr_at_rva(src, hdr, name_rva, export_blob) else {
            continue;
        };
        let ordinal = u16::try_from(ordinal_base.saturating_add(ord_idx as u32)).ok();
        raw_exports.push((func_rva, ordinal.unwrap_or(0), name));
    }

    raw_exports.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    raw_exports.dedup_by_key(|entry| entry.0);

    let pdata_index = RangeIndex::new(sorted_pdata.to_vec());
    let mut exports = Vec::with_capacity(raw_exports.len());
    for i in 0..raw_exports.len() {
        let (rva_start, ordinal, ref name) = raw_exports[i];
        let rva_end = if let Some(pf) = pdata_index.find(rva_start) {
            pf.end_address
        } else {
            let mut bound = hdr.section_end_for_rva(rva_start);
            if let Some(&(next_exp_rva, _, _)) = raw_exports.get(i + 1) {
                if next_exp_rva > rva_start {
                    bound = bound.min(next_exp_rva);
                }
            }
            let next_pdata_idx = sorted_pdata.partition_point(|f| f.begin_address <= rva_start);
            if let Some(next_pf) = sorted_pdata.get(next_pdata_idx) {
                if next_pf.begin_address > rva_start {
                    bound = bound.min(next_pf.begin_address);
                }
            }
            if bound <= rva_start {
                rva_start.saturating_add(1)
            } else {
                bound
            }
        };
        exports.push(ExportSymbol {
            rva_start,
            rva_end,
            name: name.clone(),
            ordinal: (ordinal > 0).then_some(ordinal),
        });
    }
    exports
}

fn parse_pe_source<S: PeByteSource>(
    src: &mut S,
    layout: PeLayout,
) -> anyhow::Result<ParsedPeSymbols> {
    let hdr = parse_pe_headers(src, layout)?;
    let pdata = parse_pdata(src, &hdr);
    let exports = parse_exports(src, &hdr, &pdata);
    Ok(ParsedPeSymbols {
        image_size: hdr.image_size,
        exports,
        pdata,
    })
}

/// Parses x64 PE Export Table (Tier 2) and `.pdata` `RUNTIME_FUNCTION` table (Tier 4)
/// from an on-disk PE file byte slice.
pub fn parse_pe_file_symbols(bytes: &[u8]) -> anyhow::Result<ParsedPeSymbols> {
    let mut src = SliceSource(bytes);
    parse_pe_source(&mut src, PeLayout::File)
}

/// Parses x64 PE Export Table (Tier 2) and `.pdata` `RUNTIME_FUNCTION` table (Tier 4)
/// from an in-memory mapped PE image byte slice (RVAs are direct offsets).
pub fn parse_pe_mapped_symbols(bytes: &[u8]) -> anyhow::Result<ParsedPeSymbols> {
    let mut src = SliceSource(bytes);
    parse_pe_source(&mut src, PeLayout::Mapped)
}

/// Reads an on-disk x64 PE file (reading only headers, `.pdata`, and export tables)
/// and extracts its Tier 2 exports and Tier 4 `.pdata` unwind entries.
pub fn load_pe_file_symbols(path: &Path) -> anyhow::Result<ParsedPeSymbols> {
    let mut src = FileSource::open(path)?;
    parse_pe_source(&mut src, PeLayout::File)
}

// ============================================================================
// Tier 1: Serialized Windows PDB Loader via Dynamically Loaded dbghelp.dll
// ============================================================================

#[cfg(windows)]
mod dbghelp {
    use super::{PdbLoadStatus, RangeIndex, RuntimeFunction, SymbolLoadOptions, SymbolRange};
    use std::{
        ffi::{c_void, OsString},
        mem::{size_of, zeroed},
        os::windows::{ffi::OsStringExt, io::RawHandle},
        path::Path,
        ptr, slice,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex, MutexGuard, OnceLock,
        },
    };

    const SYMOPT_UNDNAME: u32 = 0x0000_0002;
    const SYMOPT_LOAD_LINES: u32 = 0x0000_0010;
    const SYMOPT_FAIL_CRITICAL_ERRORS: u32 = 0x0000_0200;
    const SYMOPT_EXACT_SYMBOLS: u32 = 0x0000_0400;
    const SYMOPT_IGNORE_NT_SYMPATH: u32 = 0x0000_1000;
    const SYMOPT_NO_PROMPTS: u32 = 0x0008_0000;

    const SYM_PDB: i32 = 3;
    const SYM_DIA: i32 = 7;

    const SYMTAG_FUNCTION: u32 = 5;
    const SYMTAG_PUBLIC_SYMBOL: u32 = 10;
    const SYMFLAG_FUNCTION: u32 = 0x0000_0800;
    const MAX_SYM_NAME: usize = 2000;

    static DBGHELP_LOCK: Mutex<()> = Mutex::new(());
    static DBGHELP_API: OnceLock<Result<DbgHelpApi, PdbLoadStatus>> = OnceLock::new();
    static NEXT_SYM_HANDLE: AtomicUsize = AtomicUsize::new(0x0010_0000);

    // SAFETY: These declarations match the kernel32 dynamic-library loading ABI.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(filename: *const u16) -> RawHandle;
        fn GetProcAddress(module: RawHandle, proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(module: RawHandle) -> i32;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct ImagehlpModuleW64 {
        size_of_struct: u32,
        base_of_image: u64,
        image_size: u32,
        time_date_stamp: u32,
        check_sum: u32,
        num_syms: u32,
        sym_type: i32,
        module_name: [u16; 32],
        image_name: [u16; 256],
        loaded_image_name: [u16; 256],
        loaded_pdb_name: [u16; 256],
        cv_sig: u32,
        cv_data: [u16; 780],
        pdb_sig: u32,
        pdb_sig70: Guid,
        pdb_age: u32,
        pdb_unmatched: i32,
        dbg_unmatched: i32,
        line_numbers: i32,
        global_symbols: i32,
        type_info: i32,
        source_indexed: i32,
        publics: i32,
        machine_type: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct SymbolInfoW {
        size_of_struct: u32,
        type_index: u32,
        reserved: [u64; 2],
        index: u32,
        size: u32,
        mod_base: u64,
        flags: u32,
        value: u64,
        address: u64,
        register: u32,
        scope: u32,
        tag: u32,
        name_len: u32,
        max_name_len: u32,
        name: [u16; 1],
    }

    #[repr(C)]
    struct LineW64 {
        size_of_struct: u32,
        key: *mut c_void,
        line_number: u32,
        file_name: *mut u16,
        address: u64,
    }

    // SAFETY: Matches PSYM_ENUMERATESYMBOLS_CALLBACKW ABI in DbgHelp.h.
    type SymCb = unsafe extern "system" fn(*const SymbolInfoW, u32, *mut c_void) -> i32;

    // SAFETY: Matches SymSetOptions ABI in DbgHelp.h.
    type FnSymSetOptions = unsafe extern "system" fn(u32) -> u32;
    // SAFETY: Matches SymInitializeW ABI in DbgHelp.h.
    type FnSymInitializeW = unsafe extern "system" fn(RawHandle, *const u16, i32) -> i32;
    // SAFETY: Matches SymCleanup ABI in DbgHelp.h.
    type FnSymCleanup = unsafe extern "system" fn(RawHandle) -> i32;
    // SAFETY: Matches SymSetSearchPathW ABI in DbgHelp.h.
    type FnSymSetSearchPathW = unsafe extern "system" fn(RawHandle, *const u16) -> i32;
    // SAFETY: Matches SymLoadModuleExW ABI in DbgHelp.h.
    type FnSymLoadModuleExW = unsafe extern "system" fn(
        RawHandle,
        RawHandle,
        *const u16,
        *const u16,
        u64,
        u32,
        *const c_void,
        u32,
    ) -> u64;
    // SAFETY: Matches SymUnloadModule64 ABI in DbgHelp.h.
    type FnSymUnloadModule64 = unsafe extern "system" fn(RawHandle, u64) -> i32;
    // SAFETY: Matches SymGetModuleInfoW64 ABI in DbgHelp.h.
    type FnModInfo = unsafe extern "system" fn(RawHandle, u64, *mut ImagehlpModuleW64) -> i32;
    // SAFETY: Matches SymEnumSymbolsW ABI in DbgHelp.h.
    type FnEnum = unsafe extern "system" fn(RawHandle, u64, *const u16, SymCb, *mut c_void) -> i32;
    // SAFETY: Matches SymGetLineFromAddrW64 ABI in DbgHelp.h.
    type FnGetLine = unsafe extern "system" fn(RawHandle, u64, *mut u32, *mut LineW64) -> i32;

    struct LoadedLibrary(RawHandle);

    // SAFETY: An HMODULE returned by `LoadLibraryW` is a process-wide handle safe to share
    // across threads; all actual DbgHelp API calls are serialized behind `DBGHELP_LOCK`.
    unsafe impl Send for LoadedLibrary {}
    // SAFETY: An HMODULE is immutable once loaded; `FreeLibrary` only runs on drop.
    unsafe impl Sync for LoadedLibrary {}

    impl Drop for LoadedLibrary {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned HMODULE returned by `LoadLibraryW`.
                unsafe { FreeLibrary(self.0) };
            }
        }
    }

    struct DbgHelpApi {
        _lib: LoadedLibrary,
        sym_set_options: FnSymSetOptions,
        sym_initialize_w: FnSymInitializeW,
        sym_cleanup: FnSymCleanup,
        sym_set_search_path_w: FnSymSetSearchPathW,
        sym_load_module_ex_w: FnSymLoadModuleExW,
        sym_unload_module_64: FnSymUnloadModule64,
        sym_get_module_info_w64: FnModInfo,
        sym_enum_symbols_w: FnEnum,
        sym_get_line_from_addr_w64: FnGetLine,
    }

    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain([0]).collect()
    }

    impl DbgHelpApi {
        fn load(dll_name: &str) -> Result<Self, PdbLoadStatus> {
            let wide = wide_str(dll_name);
            // SAFETY: `wide` is NUL-terminated UTF-16; a non-null result is owned by `LoadedLibrary`.
            let raw = unsafe { LoadLibraryW(wide.as_ptr()) };
            if raw.is_null() {
                return Err(PdbLoadStatus::DbgHelpUnavailable);
            }
            let lib = LoadedLibrary(raw);
            let proc = |name: &'static [u8]| -> Result<*const c_void, PdbLoadStatus> {
                // SAFETY: `lib.0` is live and `name` is a NUL-terminated ASCII export name.
                let ptr = unsafe { GetProcAddress(lib.0, name.as_ptr()) };
                if ptr.is_null() {
                    Err(PdbLoadStatus::DbgHelpUnavailable)
                } else {
                    Ok(ptr)
                }
            };

            let p_set_opts = proc(b"SymSetOptions\0")?;
            let p_init = proc(b"SymInitializeW\0")?;
            let p_cleanup = proc(b"SymCleanup\0")?;
            let p_set_path = proc(b"SymSetSearchPathW\0")?;
            let p_load = proc(b"SymLoadModuleExW\0")?;
            let p_unload = proc(b"SymUnloadModule64\0")?;
            let p_mod_info = proc(b"SymGetModuleInfoW64\0")?;
            let p_enum = proc(b"SymEnumSymbolsW\0")?;
            let p_line = proc(b"SymGetLineFromAddrW64\0")?;

            // SAFETY: Each function pointer was resolved by exact export name from dbghelp.dll
            // and matches the documented DbgHelp.h x64 `extern "system"` ABI signature.
            unsafe {
                Ok(Self {
                    _lib: lib,
                    sym_set_options: std::mem::transmute::<*const c_void, FnSymSetOptions>(
                        p_set_opts,
                    ),
                    sym_initialize_w: std::mem::transmute::<*const c_void, FnSymInitializeW>(
                        p_init,
                    ),
                    sym_cleanup: std::mem::transmute::<*const c_void, FnSymCleanup>(p_cleanup),
                    sym_set_search_path_w: std::mem::transmute::<*const c_void, FnSymSetSearchPathW>(
                        p_set_path,
                    ),
                    sym_load_module_ex_w: std::mem::transmute::<*const c_void, FnSymLoadModuleExW>(
                        p_load,
                    ),
                    sym_unload_module_64: std::mem::transmute::<*const c_void, FnSymUnloadModule64>(
                        p_unload,
                    ),
                    sym_get_module_info_w64: std::mem::transmute::<*const c_void, FnModInfo>(
                        p_mod_info,
                    ),
                    sym_enum_symbols_w: std::mem::transmute::<*const c_void, FnEnum>(p_enum),
                    sym_get_line_from_addr_w64: std::mem::transmute::<*const c_void, FnGetLine>(
                        p_line,
                    ),
                })
            }
        }
    }

    /// Serialized, RAII-managed `dbghelp.dll` symbol session.
    /// Guarantees `SymCleanup` runs on drop while the global `DBGHELP_LOCK` is still held.
    pub(super) struct DbgHelpSession {
        handle: RawHandle,
        api: &'static DbgHelpApi,
        _lock: MutexGuard<'static, ()>,
    }

    impl Drop for DbgHelpSession {
        fn drop(&mut self) {
            // SAFETY: `self.handle` was initialized with `SymInitializeW`, `self.api` lives for
            // `'static`, and `self._lock` serializes all DbgHelp calls (fields drop after `drop`).
            unsafe {
                (self.api.sym_cleanup)(self.handle);
            }
        }
    }

    struct LoadedDbgModule<'a> {
        session: &'a DbgHelpSession,
        loaded_base: u64,
    }

    impl Drop for LoadedDbgModule<'_> {
        fn drop(&mut self) {
            // SAFETY: `loaded_base` was returned by `SymLoadModuleExW` for this live session.
            unsafe {
                (self.session.api.sym_unload_module_64)(self.session.handle, self.loaded_base);
            }
        }
    }

    struct RawPdbSymbol {
        rva_start: u32,
        size: u32,
        is_function_tag: bool,
        name: String,
    }

    struct EnumContext {
        loaded_base: u64,
        max_symbols: usize,
        symbols: Vec<RawPdbSymbol>,
    }

    // SAFETY: Invoked synchronously by `SymEnumSymbolsW` with valid `SymbolInfoW` and `EnumContext`.
    unsafe extern "system" fn enum_symbols_cb(
        sym_info: *const SymbolInfoW,
        symbol_size: u32,
        user_context: *mut c_void,
    ) -> i32 {
        if sym_info.is_null() || user_context.is_null() {
            return 1;
        }
        // SAFETY: `user_context` points to the live `EnumContext` passed to `SymEnumSymbolsW`.
        let ctx = unsafe { &mut *user_context.cast::<EnumContext>() };
        if ctx.symbols.len() >= ctx.max_symbols {
            return 0;
        }
        // SAFETY: `sym_info` is guaranteed non-null and initialized by `dbghelp.dll`.
        let info = unsafe { &*sym_info };
        let is_function_tag = info.tag == SYMTAG_FUNCTION;
        let is_callable = is_function_tag
            || info.tag == SYMTAG_PUBLIC_SYMBOL
            || (info.flags & SYMFLAG_FUNCTION) != 0;
        if !is_callable || info.address < ctx.loaded_base {
            return 1;
        }
        let Ok(rva_start) = u32::try_from(info.address - ctx.loaded_base) else {
            return 1;
        };
        let raw_len = (info.name_len as usize).min(MAX_SYM_NAME);
        if raw_len == 0 {
            return 1;
        }
        // SAFETY: `SymbolInfoW::name` is a flexible UTF-16 trailing array of at least `name_len`
        // code units allocated by `dbghelp.dll` before invoking this callback.
        let name_units = unsafe {
            let ptr = ptr::addr_of!((*sym_info).name).cast::<u16>();
            slice::from_raw_parts(ptr, raw_len)
        };
        let end = name_units
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_units.len());
        if end == 0 {
            return 1;
        }
        let name = OsString::from_wide(&name_units[..end])
            .to_string_lossy()
            .into_owned();
        let size = if symbol_size > 0 {
            symbol_size
        } else {
            info.size
        };
        ctx.symbols.push(RawPdbSymbol {
            rva_start,
            size,
            is_function_tag,
            name,
        });
        1
    }

    fn build_search_path(image_path: &Path, extra_paths: &[std::path::PathBuf]) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(parent) = image_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            parts.push(parent.to_string_lossy().into_owned());
        }
        for path in extra_paths {
            let s = path.to_string_lossy().into_owned();
            if !s.is_empty() && !parts.contains(&s) {
                parts.push(s);
            }
        }
        if parts.is_empty() {
            ".".to_owned()
        } else {
            parts.join(";")
        }
    }

    fn read_wide_ptr(ptr: *const u16, max_units: usize) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < max_units {
            // SAFETY: `ptr` is a NUL-terminated UTF-16 string returned by `SymGetLineFromAddrW64`
            // and bounded by `max_units`.
            let unit = unsafe { *ptr.add(len) };
            if unit == 0 {
                break;
            }
            len += 1;
        }
        if len == 0 {
            return None;
        }
        // SAFETY: `ptr` was verified non-null and readable for `len` UTF-16 units above.
        let units = unsafe { slice::from_raw_parts(ptr, len) };
        Some(OsString::from_wide(units).to_string_lossy().into_owned())
    }

    impl DbgHelpSession {
        pub(super) fn open(options: &SymbolLoadOptions) -> Result<Self, PdbLoadStatus> {
            let lock = DBGHELP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let api = DBGHELP_API
                .get_or_init(|| DbgHelpApi::load("dbghelp.dll"))
                .as_ref()
                .map_err(Clone::clone)?;
            let mut sym_opts = SYMOPT_UNDNAME
                | SYMOPT_FAIL_CRITICAL_ERRORS
                | SYMOPT_EXACT_SYMBOLS
                | SYMOPT_IGNORE_NT_SYMPATH
                | SYMOPT_NO_PROMPTS;
            if options.load_pdb_lines {
                sym_opts |= SYMOPT_LOAD_LINES;
            }
            // SAFETY: Global `DBGHELP_LOCK` is held and `api.sym_set_options` is valid.
            unsafe {
                (api.sym_set_options)(sym_opts);
            }
            let handle = NEXT_SYM_HANDLE.fetch_add(16, Ordering::Relaxed) as RawHandle;
            let init_path = wide_str(".");
            // SAFETY: `handle` is a unique synthetic session identifier with `fInvadeProcess = 0`,
            // `init_path` is NUL-terminated UTF-16, and `DBGHELP_LOCK` is held.
            let ok = unsafe { (api.sym_initialize_w)(handle, init_path.as_ptr(), 0) };
            if ok == 0 {
                return Err(PdbLoadStatus::Failed(format!(
                    "SymInitializeW failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(Self {
                handle,
                api,
                _lock: lock,
            })
        }

        pub(super) fn load_module_pdb(
            &mut self,
            name: &str,
            image_path: &Path,
            base_addr: u64,
            size_bytes: u64,
            pdata: &[RuntimeFunction],
            options: &SymbolLoadOptions,
        ) -> (PdbLoadStatus, Vec<SymbolRange>) {
            if !image_path.is_file() {
                return (PdbLoadStatus::NotFound, Vec::new());
            }
            let search = wide_str(&build_search_path(image_path, &options.pdb_search_paths));
            // SAFETY: `self.handle` is initialized and `search` is NUL-terminated UTF-16.
            unsafe {
                (self.api.sym_set_search_path_w)(self.handle, search.as_ptr());
            }
            let wide_image = wide_os(image_path.as_os_str());
            let wide_name = wide_str(name);
            let req_base = if base_addr > 0 {
                base_addr
            } else {
                0x0000_0001_0000_0000
            };
            let dll_size = u32::try_from(size_bytes).unwrap_or(0);
            // SAFETY: `self.handle` is live, wide strings are NUL-terminated, and null `hFile`/
            // `Data` request on-disk image loading via `SymLoadModuleExW`.
            let loaded_base = unsafe {
                (self.api.sym_load_module_ex_w)(
                    self.handle,
                    ptr::null_mut(),
                    wide_image.as_ptr(),
                    wide_name.as_ptr(),
                    req_base,
                    dll_size,
                    ptr::null(),
                    0,
                )
            };
            if loaded_base == 0 {
                return (PdbLoadStatus::NotFound, Vec::new());
            }
            let _module_guard = LoadedDbgModule {
                session: self,
                loaded_base,
            };

            // SAFETY: `ImagehlpModuleW64` is a plain-old-data C struct zero-initialized before
            // setting `size_of_struct`.
            let mut mod_info: ImagehlpModuleW64 = unsafe { zeroed() };
            mod_info.size_of_struct = size_of::<ImagehlpModuleW64>() as u32;
            // SAFETY: `self.handle` and `loaded_base` are live and `mod_info` has its exact ABI size.
            let info_ok = unsafe {
                (self.api.sym_get_module_info_w64)(self.handle, loaded_base, &mut mod_info)
            };
            if info_ok == 0 || (mod_info.sym_type != SYM_PDB && mod_info.sym_type != SYM_DIA) {
                // Reject SymExport / SymNone / SymCoff so dbghelp never shadows Tiers 2..4.
                return (PdbLoadStatus::NotFound, Vec::new());
            }

            let mask = wide_str("*");
            let mut ctx = EnumContext {
                loaded_base,
                max_symbols: options.max_pdb_symbols_per_module.max(1),
                symbols: Vec::new(),
            };
            // SAFETY: `self.handle` and `loaded_base` are live, `mask` is NUL-terminated, and
            // `ctx` remains pinned on the stack for the synchronous duration of `SymEnumSymbolsW`.
            let _ = unsafe {
                (self.api.sym_enum_symbols_w)(
                    self.handle,
                    loaded_base,
                    mask.as_ptr(),
                    enum_symbols_cb,
                    (&mut ctx as *mut EnumContext).cast(),
                )
            };
            if ctx.symbols.is_empty() {
                return (PdbLoadStatus::NotFound, Vec::new());
            }

            // Sort by RVA start, preferring real `SymTagFunction` entries with nonzero size.
            ctx.symbols.sort_by(|a, b| {
                a.rva_start
                    .cmp(&b.rva_start)
                    .then_with(|| b.is_function_tag.cmp(&a.is_function_tag))
                    .then_with(|| b.size.cmp(&a.size))
                    .then_with(|| a.name.cmp(&b.name))
            });
            ctx.symbols.dedup_by(|a, b| a.rva_start == b.rva_start);

            let pdata_index = RangeIndex::new(pdata.to_vec());
            let image_end = if mod_info.image_size > 0 {
                mod_info.image_size
            } else {
                u32::try_from(size_bytes).unwrap_or(u32::MAX)
            };
            let query_lines = options.load_pdb_lines && mod_info.line_numbers != 0;

            let mut ranges = Vec::with_capacity(ctx.symbols.len());
            for i in 0..ctx.symbols.len() {
                let sym = &ctx.symbols[i];
                let rva_end = if sym.size > 0 {
                    sym.rva_start.saturating_add(sym.size)
                } else if let Some(pf) = pdata_index.find(sym.rva_start) {
                    pf.end_address
                } else {
                    let mut bound = image_end;
                    if let Some(next_sym) = ctx.symbols.get(i + 1) {
                        if next_sym.rva_start > sym.rva_start {
                            bound = bound.min(next_sym.rva_start);
                        }
                    }
                    let next_pf_idx = pdata.partition_point(|f| f.begin_address <= sym.rva_start);
                    if let Some(next_pf) = pdata.get(next_pf_idx) {
                        if next_pf.begin_address > sym.rva_start {
                            bound = bound.min(next_pf.begin_address);
                        }
                    }
                    if bound <= sym.rva_start {
                        sym.rva_start.saturating_add(1)
                    } else {
                        bound
                    }
                };
                if rva_end <= sym.rva_start {
                    continue;
                }
                let (file, line) = if query_lines && sym.is_function_tag {
                    let mut disp = 0u32;
                    let mut line_info = LineW64 {
                        size_of_struct: size_of::<LineW64>() as u32,
                        key: ptr::null_mut(),
                        line_number: 0,
                        file_name: ptr::null_mut(),
                        address: 0,
                    };
                    // SAFETY: `self.handle` and `loaded_base` are live; output structs are writable.
                    let ok = unsafe {
                        (self.api.sym_get_line_from_addr_w64)(
                            self.handle,
                            loaded_base.saturating_add(u64::from(sym.rva_start)),
                            &mut disp,
                            &mut line_info,
                        )
                    };
                    if ok != 0 && line_info.line_number > 0 {
                        (
                            read_wide_ptr(line_info.file_name, 4096),
                            Some(line_info.line_number),
                        )
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };

                ranges.push(SymbolRange {
                    rva_start: sym.rva_start,
                    rva_end,
                    name: sym.name.clone(),
                    signature: None,
                    file,
                    line,
                });
            }
            let count = ranges.len();
            if count == 0 {
                (PdbLoadStatus::NotFound, ranges)
            } else {
                (
                    PdbLoadStatus::Loaded {
                        symbol_count: count,
                    },
                    ranges,
                )
            }
        }
    }

    #[cfg(test)]
    pub(super) fn probe_missing_dll_degradation() -> PdbLoadStatus {
        match DbgHelpApi::load("zen2top_nonexistent_dbghelp_probe.dll") {
            Ok(_) => PdbLoadStatus::Failed("unexpectedly loaded missing DLL".into()),
            Err(status) => status,
        }
    }
}

#[cfg(all(test, windows))]
mod dbghelp_unit_tests {
    use super::*;

    #[test]
    fn missing_dbghelp_dll_degrades_gracefully_without_panicking() {
        assert_eq!(
            dbghelp::probe_missing_dll_degradation(),
            PdbLoadStatus::DbgHelpUnavailable
        );
    }
}
