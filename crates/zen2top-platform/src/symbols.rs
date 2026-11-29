//! 4-tier x64 symbol resolver (`PDB` > `PE Export` > `Sidecar .zen2sym.json` > `PE .pdata`).

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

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

impl SymbolTier {
    fn identity_tag(self) -> &'static str {
        match self {
            Self::Pdb => "pdb",
            Self::PeExport => "pe-export",
            Self::SidecarMap => "sidecar-map",
            Self::Pdata => "pdata",
            Self::Raw => "raw",
        }
    }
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
    /// Stable selected-range identity, independent of the sampled RVA.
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

impl TieredSymbolResolver {
    pub fn new() -> Self {
        Self::default()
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
    }
    pub fn unload_module(&mut self, name: &str) {
        self.modules.remove(&module_key(name));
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
            *index = RangeIndex::new(std::mem::take(&mut index.entries));
        }
        Ok(n)
    }
    pub fn clear_sidecar(&mut self) {
        self.sidecar.clear();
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

fn strip_module_qualifier<'a>(signature: &'a str, module_name: &str) -> Option<&'a str> {
    let prefix = signature.get(..module_name.len())?;
    if !prefix.eq_ignore_ascii_case(module_name) {
        return None;
    }
    signature.get(module_name.len()..)?.strip_prefix('!')
}

fn resolved_identity_key(module_key: &str, module_name: &str, range: &ResolvedRange) -> String {
    let (name, signature) = match range.tier {
        SymbolTier::Pdb => (range.name.as_str(), range.signature.as_str()),
        SymbolTier::PeExport | SymbolTier::SidecarMap => (
            range.name.as_str(),
            strip_module_qualifier(&range.signature, module_name).unwrap_or(&range.signature),
        ),
        // These names/signatures are synthesized with the caller's module
        // spelling. The normalized module and selected bounds are sufficient.
        SymbolTier::Pdata | SymbolTier::Raw => ("", ""),
    };
    // Text fields are length-prefixed (in UTF-8 bytes) so separators in a
    // module, symbol name, or signature cannot make distinct identities alias.
    format!(
        "{}:{}:{}:{:X}:{:X}:{}:{}:{}:{}",
        module_key.len(),
        module_key,
        range.tier.identity_tag(),
        range.start,
        range.end,
        name.len(),
        name,
        signature.len(),
        signature,
    )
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
        let key = resolved_identity_key(&module_key, module_name, &range);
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
        for m in self.modules.values() {
            let end = m.base_addr.saturating_add(m.size_bytes);
            if m.size_bytes > 0 && (m.base_addr..end).contains(&va) {
                return self.resolve(&m.name, u32::try_from(va - m.base_addr).unwrap_or(u32::MAX));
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

#[cfg(test)]
mod identity_key_tests {
    use super::*;

    fn resolved_range(name: &str, signature: &str) -> ResolvedRange {
        ResolvedRange {
            tier: SymbolTier::Pdb,
            start: 0x100,
            end: 0x200,
            name: name.into(),
            display_name: name.into(),
            signature: signature.into(),
            file_line: None,
        }
    }

    #[test]
    fn identity_key_length_prefixes_delimiter_bearing_module_and_symbol_fields() {
        let module = r"C:\symbols:cache\client.dll";
        let normalized_module = module_key(module);
        let left = resolved_range("a:b|c", "d!e");
        // Without lengths, both name/signature pairs collapse to `a:b|c:d!e`
        // when joined with the field separator `:`.
        let right = resolved_range("a", "b|c:d!e");

        assert_ne!(
            resolved_identity_key(&normalized_module, module, &left),
            resolved_identity_key(&normalized_module, module, &right)
        );

        let other_module = r"C:\symbols\cache:client.dll";
        assert_ne!(
            resolved_identity_key(&normalized_module, module, &left),
            resolved_identity_key(&module_key(other_module), other_module, &left)
        );
    }

    #[test]
    fn identity_key_distinguishes_missing_pdb_signature_from_explicit_empty() {
        let module = r"C:\symbols:cache\client.dll";
        let registered = |signature| RegisteredModule {
            name: module.into(),
            base_addr: 0,
            size_bytes: 0,
            pdb_loaded: true,
            pdb_symbols: RangeIndex::new(vec![SymbolRange {
                rva_start: 0x100,
                rva_end: 0x200,
                name: "same_fn".into(),
                signature,
                ..Default::default()
            }]),
            exports: RangeIndex::default(),
            pdata: RangeIndex::default(),
        };
        let missing = registered(None);
        let explicit_empty = registered(Some(String::new()));
        let missing_range = resolve_range(module, 0x110, Some(&missing), None);
        let empty_range = resolve_range(module, 0x110, Some(&explicit_empty), None);

        assert_eq!(missing_range.signature, "same_fn");
        assert_eq!(empty_range.signature, "");
        let normalized_module = module_key(module);
        assert_ne!(
            resolved_identity_key(&normalized_module, module, &missing_range),
            resolved_identity_key(&normalized_module, module, &empty_range)
        );
    }
}
