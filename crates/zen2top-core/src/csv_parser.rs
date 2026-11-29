use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maps logical CPU IDs to CCX IDs on AMD Zen 2 topologies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CcxTopology {
    cpu_to_ccx: BTreeMap<usize, usize>,
}

impl CcxTopology {
    /// Default Ryzen 5 3600X topology: 12 logical CPUs (0..=5 -> CCX0, 6..=11 -> CCX1).
    pub fn zen2_ryzen_3600x() -> Self {
        let pairs: Vec<(usize, usize)> = (0..12).map(|cpu| (cpu, usize::from(cpu >= 6))).collect();
        Self::from_cpu_ccx_pairs(&pairs)
    }

    pub fn from_cpu_ccx_pairs(pairs: &[(usize, usize)]) -> Self {
        Self {
            cpu_to_ccx: pairs.iter().copied().collect(),
        }
    }

    pub fn ccx_for_cpu(&self, cpu_id: usize) -> Option<usize> {
        self.cpu_to_ccx.get(&cpu_id).copied()
    }

    /// Logical CPUs represented by the topology, in increasing identity order.
    pub fn cpu_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.cpu_to_ccx.keys().copied()
    }
}

impl Default for CcxTopology {
    fn default() -> Self {
        Self::zen2_ryzen_3600x()
    }
}

/// Parsing and metric derivation options for `report_core.csv`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsvSampleOptions {
    pub affinity_mask: Option<u64>,
    pub base_mhz: f64,
    pub interval_sec: f64,
    pub topology: CcxTopology,
}

impl Default for CsvSampleOptions {
    fn default() -> Self {
        Self {
            affinity_mask: None,
            base_mhz: 3800.0,
            interval_sec: 1.0,
            topology: CcxTopology::zen2_ryzen_3600x(),
        }
    }
}

/// Shared Core PMC and fixed MSR counters for per-CPU rows and aggregates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCounters {
    /// Canonical counter names measured in every constituent row/window.
    #[serde(default)]
    pub present: BTreeSet<String>,
    pub inst: f64,
    pub aperf: f64,
    pub mperf: f64,
    pub cycles: f64,
    pub ret_uops: f64,
    pub dc_dem_l3: f64,
    pub dc_dem_dram: f64,
    pub dc_hwpf_l3: f64,
    pub dc_hwpf_dram: f64,
    pub l1_dc_miss: f64,
    pub l2_dc_miss: f64,
    pub l1_ic_miss: f64,
    pub l2_ic_miss: f64,
    pub l2_pf_l3: f64,
    pub l2_pf_dram: f64,
    pub branches: f64,
    pub branch_miss: f64,
    pub l1_itlb_hit: f64,
    pub l1_itlb_miss_l2_hit: f64,
    pub l2_itlb_miss: f64,
    pub l1_dtlb_miss_l2_hit: f64,
    pub l2_dtlb_miss: f64,
    pub dc_cross_ccx: f64,
    pub locks_serial: f64,
    pub dec_uops: f64,
    pub oc_uops: f64,
    pub stlf_interlock: f64,
    pub misal_access: f64,
}

impl CoreCounters {
    pub fn has(&self, key: &str) -> bool {
        self.present.contains(key)
    }

    pub fn has_all(&self, keys: &[&str]) -> bool {
        keys.iter().all(|key| self.has(key))
    }

    /// Reject aggregates whose counts cannot be persisted without loss.
    pub fn validate_raw_counts(&self) -> Result<()> {
        for (name, value) in [
            ("inst", self.inst),
            ("aperf", self.aperf),
            ("mperf", self.mperf),
            ("cycles", self.cycles),
            ("ret_uops", self.ret_uops),
            ("dc_dem_l3", self.dc_dem_l3),
            ("dc_dem_dram", self.dc_dem_dram),
            ("dc_hwpf_l3", self.dc_hwpf_l3),
            ("dc_hwpf_dram", self.dc_hwpf_dram),
            ("l1_dc_miss", self.l1_dc_miss),
            ("l2_dc_miss", self.l2_dc_miss),
            ("l1_ic_miss", self.l1_ic_miss),
            ("l2_ic_miss", self.l2_ic_miss),
            ("l2_pf_l3", self.l2_pf_l3),
            ("l2_pf_dram", self.l2_pf_dram),
            ("branches", self.branches),
            ("branch_miss", self.branch_miss),
            ("l1_itlb_hit", self.l1_itlb_hit),
            ("l1_itlb_miss_l2_hit", self.l1_itlb_miss_l2_hit),
            ("l2_itlb_miss", self.l2_itlb_miss),
            ("l1_dtlb_miss_l2_hit", self.l1_dtlb_miss_l2_hit),
            ("l2_dtlb_miss", self.l2_dtlb_miss),
            ("dc_cross_ccx", self.dc_cross_ccx),
            ("locks_serial", self.locks_serial),
            ("dec_uops", self.dec_uops),
            ("oc_uops", self.oc_uops),
            ("stlf_interlock", self.stlf_interlock),
            ("misal_access", self.misal_access),
        ] {
            if self.has(name) {
                checked_raw_count(value).map_err(|err| anyhow::anyhow!("{name}: {err}"))?;
            }
        }
        Ok(())
    }

    /// Accumulates all counter fields from `other` into `self`.
    pub fn add_assign(&mut self, o: &Self) {
        self.present.retain(|key| o.present.contains(key));
        self.inst += o.inst;
        self.aperf += o.aperf;
        self.mperf += o.mperf;
        self.cycles += o.cycles;
        self.ret_uops += o.ret_uops;
        self.dc_dem_l3 += o.dc_dem_l3;
        self.dc_dem_dram += o.dc_dem_dram;
        self.dc_hwpf_l3 += o.dc_hwpf_l3;
        self.dc_hwpf_dram += o.dc_hwpf_dram;
        self.l1_dc_miss += o.l1_dc_miss;
        self.l2_dc_miss += o.l2_dc_miss;
        self.l1_ic_miss += o.l1_ic_miss;
        self.l2_ic_miss += o.l2_ic_miss;
        self.l2_pf_l3 += o.l2_pf_l3;
        self.l2_pf_dram += o.l2_pf_dram;
        self.branches += o.branches;
        self.branch_miss += o.branch_miss;
        self.l1_itlb_hit += o.l1_itlb_hit;
        self.l1_itlb_miss_l2_hit += o.l1_itlb_miss_l2_hit;
        self.l2_itlb_miss += o.l2_itlb_miss;
        self.l1_dtlb_miss_l2_hit += o.l1_dtlb_miss_l2_hit;
        self.l2_dtlb_miss += o.l2_dtlb_miss;
        self.dc_cross_ccx += o.dc_cross_ccx;
        self.locks_serial += o.locks_serial;
        self.dec_uops += o.dec_uops;
        self.oc_uops += o.oc_uops;
        self.stlf_interlock += o.stlf_interlock;
        self.misal_access += o.misal_access;
    }

    fn canonical_key(key: &str) -> Option<&'static str> {
        Some(match key {
            "inst" | "irperf" => "inst",
            "aperf" => "aperf",
            "mperf" => "mperf",
            "cycles" => "cycles",
            "ret_uops" | "0x4300c1" => "ret_uops",
            "dc_dem_l3" | "0x430243" => "dc_dem_l3",
            "dc_dem_dram" | "0x430843" => "dc_dem_dram",
            "dc_hwpf_l3" | "0x43025a" => "dc_hwpf_l3",
            "dc_hwpf_dram" | "0x43085a" => "dc_hwpf_dram",
            "l1_dc_miss" | "0x43c860" => "l1_dc_miss",
            "l2_dc_miss" | "0x430864" => "l2_dc_miss",
            "l1_ic_miss" | "0x431060" => "l1_ic_miss",
            "l2_ic_miss" | "0x430164" => "l2_ic_miss",
            "l2_pf_l3" | "0x431f71" => "l2_pf_l3",
            "l2_pf_dram" | "0x431f72" => "l2_pf_dram",
            "branches" | "0x4300c2" => "branches",
            "branch_miss" | "0x4300c3" => "branch_miss",
            "l1_itlb_hit" | "0x430794" => "l1_itlb_hit",
            "l1_itlb_miss_l2_hit" | "0x430084" => "l1_itlb_miss_l2_hit",
            "l2_itlb_miss" | "0x430785" => "l2_itlb_miss",
            "l1_dtlb_miss_l2_hit" | "0x430f45" => "l1_dtlb_miss_l2_hit",
            "l2_dtlb_miss" | "0x43f045" => "l2_dtlb_miss",
            "dc_cross_ccx" | "0x430443" => "dc_cross_ccx",
            "locks_serial" | "0x430325" => "locks_serial",
            "dec_uops" | "0x4301aa" => "dec_uops",
            "oc_uops" | "0x4302aa" => "oc_uops",
            "stlf_interlock" | "0x430224" => "stlf_interlock",
            "misal_access" | "0x430047" => "misal_access",
            _ => return None,
        })
    }

    fn apply_key(&mut self, key: &str, v: f64) {
        match key {
            "inst" => self.inst = v,
            "aperf" => self.aperf = v,
            "mperf" => self.mperf = v,
            "cycles" => self.cycles = v,
            "ret_uops" => self.ret_uops = v,
            "dc_dem_l3" => self.dc_dem_l3 = v,
            "dc_dem_dram" => self.dc_dem_dram = v,
            "dc_hwpf_l3" => self.dc_hwpf_l3 = v,
            "dc_hwpf_dram" => self.dc_hwpf_dram = v,
            "l1_dc_miss" => self.l1_dc_miss = v,
            "l2_dc_miss" => self.l2_dc_miss = v,
            "l1_ic_miss" => self.l1_ic_miss = v,
            "l2_ic_miss" => self.l2_ic_miss = v,
            "l2_pf_l3" => self.l2_pf_l3 = v,
            "l2_pf_dram" => self.l2_pf_dram = v,
            "branches" => self.branches = v,
            "branch_miss" => self.branch_miss = v,
            "l1_itlb_hit" => self.l1_itlb_hit = v,
            "l1_itlb_miss_l2_hit" => self.l1_itlb_miss_l2_hit = v,
            "l2_itlb_miss" => self.l2_itlb_miss = v,
            "l1_dtlb_miss_l2_hit" => self.l1_dtlb_miss_l2_hit = v,
            "l2_dtlb_miss" => self.l2_dtlb_miss = v,
            "dc_cross_ccx" => self.dc_cross_ccx = v,
            "locks_serial" => self.locks_serial = v,
            "dec_uops" => self.dec_uops = v,
            "oc_uops" => self.oc_uops = v,
            "stlf_interlock" => self.stlf_interlock = v,
            "misal_access" => self.misal_access = v,
            _ => unreachable!("validated counter key"),
        }
        self.present.insert(key.to_owned());
    }
}

/// Parsed per-logical-CPU counters and derived free-base metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCsvRow {
    pub cpu_id: usize,
    pub ccx_id: usize,
    #[serde(flatten)]
    pub counters: CoreCounters,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub eff_ghz: f64,
    pub c0_pct: f64,
    #[serde(default)]
    pub valid: CoreMetricValidity,
}

/// Aggregated core counters for a single CCX or across all included CPUs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCsvAggregate {
    pub ccx_id: Option<usize>,
    pub cpu_count: usize,
    #[serde(flatten)]
    pub counters: CoreCounters,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub eff_ghz: f64,
    pub c0_pct: f64,
    #[serde(default)]
    pub valid: CoreMetricValidity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreMetricValidity {
    pub ipc: bool,
    pub actual_cpi: bool,
    pub eff_ghz: bool,
    pub c0_pct: bool,
}

/// Complete parsed result for a `report_core.csv` sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedCoreCsv {
    pub per_cpu: Vec<CoreCsvRow>,
    pub ccx_totals: Vec<CoreCsvAggregate>,
    pub total: CoreCsvAggregate,
}

/// Parsed per-CCX (or total) L3 uncore counters and derived metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CcxL3Row {
    #[serde(default)]
    pub present: BTreeSet<String>,
    #[serde(default)]
    pub hit_valid: bool,
    #[serde(default)]
    pub lat_cyc_valid: bool,
    #[serde(default)]
    pub lat_ns_valid: bool,
    pub ccx_id: usize,
    pub l3_access: f64,
    pub l3_miss: f64,
    pub l3_lat: f64,
    pub l3_mtype: f64,
    pub l3_hit_pct: f64,
    pub lat_cyc: f64,
    pub lat_ns: f64,
}

impl CcxL3Row {
    pub fn has(&self, key: &str) -> bool {
        self.present.contains(key)
    }
}

/// Complete parsed result for a `report_l3.csv` sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedL3Csv {
    pub per_ccx: Vec<CcxL3Row>,
    pub total: CcxL3Row,
}

/// A ratio is available only with a finite, nonnegative numerator and positive denominator.
pub(crate) fn checked_ratio(num: f64, den: f64) -> Option<f64> {
    if num.is_finite() && num >= 0.0 && den.is_finite() && den > 0.0 {
        let value = num / den;
        return value.is_finite().then_some(value);
    }
    None
}

/// Raw baseline counts use u64, while live aggregation uses f64. Restrict
/// the shared domain to exact integers below 2^53 so neither conversion nor
/// an accumulated counter silently rounds to another integer.
pub fn checked_raw_count(value: f64) -> Result<u64> {
    if !value.is_finite()
        || !(0.0..9_007_199_254_740_992.0).contains(&value)
        || value.fract() != 0.0
    {
        bail!("counter is outside the exact raw-count domain: {value}");
    }
    Ok(value as u64)
}

fn parse_counter(cell: &str) -> Result<f64> {
    // Parse the decimal representation exactly before converting to f64.
    // Scientific notation and trailing decimal zeros are accepted, but a
    // fractional count must not become an integer through f64 rounding.
    let clean = cell.trim();
    let clean = clean.strip_prefix('+').unwrap_or(clean);
    let (mantissa, exponent) = match clean.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>()?),
        None => (clean, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        bail!("invalid raw counter: {cell}");
    }
    let digits = format!("{whole}{fraction}");
    let mut significant = digits.trim_start_matches('0').to_owned();
    if significant.is_empty() {
        return Ok(0.0);
    }
    let scale = i64::from(exponent) - fraction.len() as i64;
    if scale < 0 {
        let remove = usize::try_from(-scale)?;
        if remove > significant.len()
            || !significant[significant.len() - remove..]
                .bytes()
                .all(|b| b == b'0')
        {
            bail!("fractional raw counter: {cell}");
        }
        significant.truncate(significant.len() - remove);
    } else {
        let zeros = usize::try_from(scale)?;
        if zeros > 16 || significant.len() + zeros > 16 {
            bail!("raw counter exceeds exact integer range: {cell}");
        }
        significant.extend(std::iter::repeat_n('0', zeros));
    }
    let count: u64 = significant.parse()?;
    if count >= (1u64 << 53) {
        bail!("raw counter exceeds exact integer range: {cell}");
    }
    Ok(count as f64)
}

fn parse_id_token(cell: &str, prefixes: &[&str]) -> Result<usize> {
    let clean = cell.trim().to_ascii_lowercase();
    let token = prefixes
        .iter()
        .find_map(|prefix| clean.strip_prefix(prefix))
        .map(str::trim)
        .unwrap_or(&clean);
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid row identity: {cell}");
    }
    Ok(token.parse()?)
}

/// Counter CSVs contain scalar fields; quoted commas are handled and invalid quoting rejected.
fn cells(line: &str) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut closed = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    closed = true;
                }
            }
            '"' if !closed && field.trim().is_empty() => {
                field.clear();
                quoted = true;
            }
            '"' => bail!("unexpected quote in CSV field"),
            ',' if !quoted => {
                fields.push(std::mem::take(&mut field));
                closed = false;
            }
            c if closed && !c.is_whitespace() => bail!("unexpected text after CSV quote"),
            c if !closed => field.push(c),
            _ => {}
        }
    }
    if quoted {
        bail!("unterminated CSV quote");
    }
    fields.push(field);
    Ok(fields)
}

fn parse_headers(
    line: &str,
    namespace: &str,
    identity: &str,
    canonical: impl Fn(&str) -> Option<&'static str>,
) -> Result<Vec<&'static str>> {
    let mut seen = BTreeSet::new();
    cells(line)?
        .iter()
        .map(|raw| {
            let clean = raw.trim().to_ascii_lowercase();
            let (header, qualified) = if let Some((prefix, rest)) = clean.split_once('/') {
                if prefix != namespace || rest.contains('/') {
                    bail!("wrong CSV event namespace: {raw}");
                }
                (rest, true)
            } else {
                (clean.as_str(), false)
            };
            let (key, assigned) = match header.split_once('=') {
                Some((lhs, rhs)) => {
                    let lhs = lhs.trim();
                    let rhs = rhs.trim();
                    let rhs = if rhs.starts_with('(') {
                        rhs.strip_prefix('(')
                            .and_then(|v| v.strip_suffix(')'))
                            .ok_or_else(|| anyhow::anyhow!("malformed explicit event: {raw}"))?
                    } else {
                        rhs
                    };
                    let Some(right) = canonical(rhs.trim()) else {
                        bail!("unknown explicit counter identity: {raw}");
                    };
                    if canonical(lhs).is_some_and(|left| left != right) {
                        bail!("conflicting counter aliases: {raw}");
                    }
                    if lhs.is_empty() {
                        bail!("empty event alias: {raw}");
                    }
                    (right, true)
                }
                None => (
                    canonical(header)
                        .ok_or_else(|| anyhow::anyhow!("unknown CSV header: {raw}"))?,
                    false,
                ),
            };
            if key == identity && (qualified || assigned) {
                bail!("row identity is not an event: {raw}");
            }
            if !seen.insert(key) {
                bail!("duplicate CSV header: {key}");
            }
            Ok(key)
        })
        .collect()
}

fn included_by_mask(cpu_id: usize, mask: Option<u64>) -> bool {
    mask.is_none_or(|m| cpu_id < 64 && ((m >> cpu_id) & 1) != 0)
}

fn derive_core_metrics(
    c: &CoreCounters,
    base_mhz: f64,
    interval_sec: f64,
) -> (f64, f64, f64, f64, CoreMetricValidity) {
    let cycles = if c.has("aperf") {
        Some(c.aperf)
    } else if c.has("cycles") {
        Some(c.cycles)
    } else {
        None
    };
    let ipc = cycles
        .filter(|_| c.has("inst"))
        .and_then(|cyc| checked_ratio(c.inst, cyc));
    let cpi = cycles
        .filter(|_| c.has("inst"))
        .and_then(|cyc| checked_ratio(cyc, c.inst));
    let ghz = c
        .has_all(&["aperf", "mperf"])
        .then(|| checked_ratio(c.aperf, c.mperf))
        .flatten()
        .and_then(|ratio| checked_ratio(ratio * base_mhz, 1000.0));
    let c0 = c
        .has("mperf")
        .then(|| checked_ratio(c.mperf, base_mhz * 1e6 * interval_sec))
        .flatten()
        .map(|v| (v * 100.0).clamp(0.0, 100.0));
    (
        ipc.unwrap_or_default(),
        cpi.unwrap_or_default(),
        ghz.unwrap_or_default(),
        c0.unwrap_or_default(),
        CoreMetricValidity {
            ipc: ipc.is_some(),
            actual_cpi: cpi.is_some(),
            eff_ghz: ghz.is_some(),
            c0_pct: c0.is_some(),
        },
    )
}

fn aggregate_rows(ccx_id: Option<usize>, rows: &[&CoreCsvRow], base_mhz: f64) -> CoreCsvAggregate {
    let mut agg = CoreCsvAggregate {
        ccx_id,
        cpu_count: rows.len(),
        ..Default::default()
    };
    if let Some((first, rest)) = rows.split_first() {
        agg.counters = first.counters.clone();
        for row in rest {
            agg.counters.add_assign(&row.counters);
        }
        let (ipc, actual_cpi, eff_ghz, _, mut valid) =
            derive_core_metrics(&agg.counters, base_mhz, 1.0);
        agg.ipc = ipc;
        agg.actual_cpi = actual_cpi;
        agg.eff_ghz = eff_ghz;
        valid.c0_pct = rows.iter().all(|r| r.valid.c0_pct);
        if valid.c0_pct {
            agg.c0_pct = rows.iter().map(|r| r.c0_pct).sum::<f64>() / rows.len() as f64;
        }
        agg.valid = valid;
    }
    agg
}

/// Parse a core sample, rejecting ambiguous identities and malformed measured values.
pub fn parse_report_core_csv(csv: &str, opts: &CsvSampleOptions) -> Result<ParsedCoreCsv> {
    if !opts.base_mhz.is_finite()
        || opts.base_mhz <= 0.0
        || !opts.interval_sec.is_finite()
        || opts.interval_sec <= 0.0
    {
        bail!("invalid core sample clock or interval");
    }
    let mut lines = csv
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let Some(header) = lines.next() else {
        bail!("report_core.csv missing header");
    };
    let headers = parse_headers(header, "core", "cpu", |key| match key {
        "cpu" | "core" | "cpu_id" | "core_id" | "logical_cpu" => Some("cpu"),
        _ => CoreCounters::canonical_key(key),
    })?;
    if !headers.contains(&"cpu")
        || !headers.contains(&"inst")
        || !headers.contains(&"mperf")
        || !(headers.contains(&"aperf") || headers.contains(&"cycles"))
    {
        bail!("core CSV missing CPU identity or required fixed counter");
    }
    let mut per_cpu = Vec::new();
    let mut seen = BTreeSet::new();
    for line in lines {
        let fields = cells(line)?;
        if fields.len() != headers.len() {
            bail!("invalid core CSV row width");
        }
        let mut row = CoreCsvRow::default();
        for (&key, cell) in headers.iter().zip(&fields) {
            if key == "cpu" {
                row.cpu_id = parse_id_token(cell, &["logical cpu ", "core ", "cpu "])?;
            } else {
                row.counters.apply_key(key, parse_counter(cell)?);
            }
        }
        if !seen.insert(row.cpu_id) {
            bail!("duplicate logical CPU {}", row.cpu_id);
        }
        if !included_by_mask(row.cpu_id, opts.affinity_mask) {
            continue;
        }
        let Some(ccx_id) = opts.topology.ccx_for_cpu(row.cpu_id) else {
            bail!("unknown logical CPU {}", row.cpu_id);
        };
        row.ccx_id = ccx_id;
        // A contradictory observed pair cannot become usable when added to a
        // different CPU or sample with a compensating count. Keep its raw
        // values for inspection but exclude both from usable counter coverage.
        if row.counters.has_all(&["branches", "branch_miss"])
            && row.counters.branch_miss > row.counters.branches
        {
            row.counters.present.remove("branches");
            row.counters.present.remove("branch_miss");
        }
        (row.ipc, row.actual_cpi, row.eff_ghz, row.c0_pct, row.valid) =
            derive_core_metrics(&row.counters, opts.base_mhz, opts.interval_sec);
        per_cpu.push(row);
    }
    if per_cpu.is_empty() {
        bail!("core CSV has no included CPU rows");
    }
    let mut by_ccx: BTreeMap<usize, Vec<&CoreCsvRow>> = BTreeMap::new();
    for r in &per_cpu {
        by_ccx.entry(r.ccx_id).or_default().push(r);
    }
    let ccx_totals = by_ccx
        .into_iter()
        .map(|(id, rows)| aggregate_rows(Some(id), &rows, opts.base_mhz))
        .collect();
    let all_refs: Vec<&CoreCsvRow> = per_cpu.iter().collect();
    let total = aggregate_rows(None, &all_refs, opts.base_mhz);
    total.counters.validate_raw_counts()?;
    Ok(ParsedCoreCsv {
        per_cpu,
        ccx_totals,
        total,
    })
}

fn finalize_l3_row(row: &mut CcxL3Row, eff_ghz: f64) {
    let hit = (row.has("l3_access") && row.has("l3_miss") && row.l3_miss <= row.l3_access)
        .then(|| checked_ratio(row.l3_access - row.l3_miss, row.l3_access))
        .flatten();
    let lat = (row.has("l3_lat") && row.has("l3_mtype"))
        .then(|| checked_ratio(row.l3_lat * 16.0, row.l3_mtype))
        .flatten();
    let ns = lat.and_then(|v| checked_ratio(v, eff_ghz));
    row.l3_hit_pct = hit.unwrap_or_default() * 100.0;
    row.lat_cyc = lat.unwrap_or_default();
    row.lat_ns = ns.unwrap_or_default();
    row.hit_valid = hit.is_some();
    row.lat_cyc_valid = lat.is_some();
    row.lat_ns_valid = ns.is_some();
}

/// Parse a CCX L3 sample. Missing optional counter columns stay unavailable.
pub fn parse_report_l3_csv(csv: &str, eff_ghz: f64) -> Result<ParsedL3Csv> {
    let mut lines = csv
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let Some(header) = lines.next() else {
        bail!("report_l3.csv missing header");
    };
    let headers = parse_headers(header, "l3", "ccx", |key| {
        Some(match key {
            "ccx" | "ccx_id" | "l3" | "socket_ccx" => "ccx",
            "l3_access" | "0xff0f00000040ff04" => "l3_access",
            "l3_miss" | "0xff0f000000400104" => "l3_miss",
            "l3_lat" | "0xff0f000000400090" => "l3_lat",
            "l3_mtype" | "0xff0f000000401f9a" => "l3_mtype",
            _ => return None,
        })
    })?;
    if !headers.contains(&"ccx") || headers.len() < 2 {
        bail!("L3 CSV missing identity or counters");
    }
    let mut per_ccx = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = CcxL3Row::default();
    for line in lines {
        let fields = cells(line)?;
        if fields.len() != headers.len() {
            bail!("invalid L3 CSV row width");
        }
        let mut row = CcxL3Row::default();
        for (&key, cell) in headers.iter().zip(&fields) {
            if key == "ccx" {
                row.ccx_id = parse_id_token(cell, &["ccx "])?;
                continue;
            }
            let value = parse_counter(cell)?;
            match key {
                "l3_access" => row.l3_access = value,
                "l3_miss" => row.l3_miss = value,
                "l3_lat" => row.l3_lat = value,
                "l3_mtype" => row.l3_mtype = value,
                _ => unreachable!("validated L3 header"),
            }
            row.present.insert(key.to_owned());
        }
        if !seen.insert(row.ccx_id) {
            bail!("duplicate CCX {}", row.ccx_id);
        }
        if row.has("l3_access") && row.has("l3_miss") && row.l3_miss > row.l3_access {
            row.present.remove("l3_access");
            row.present.remove("l3_miss");
        }
        finalize_l3_row(&mut row, eff_ghz);
        if per_ccx.is_empty() {
            total.present = row.present.clone();
        } else {
            total.present.retain(|key| row.present.contains(key));
        }
        total.l3_access += row.l3_access;
        total.l3_miss += row.l3_miss;
        total.l3_lat += row.l3_lat;
        total.l3_mtype += row.l3_mtype;
        per_ccx.push(row);
    }
    if per_ccx.is_empty() {
        bail!("L3 CSV has no rows");
    }
    for value in [total.l3_access, total.l3_miss, total.l3_lat, total.l3_mtype] {
        checked_raw_count(value)?;
    }
    finalize_l3_row(&mut total, eff_ghz);
    Ok(ParsedL3Csv { per_ccx, total })
}
