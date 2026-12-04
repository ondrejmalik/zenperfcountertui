use serde::{Deserialize, Serialize};

use anyhow::{ensure, Context};

use crate::packs::{pack_core_pmcs, resolve_preset, MetricPack, PresetId};

/// Per-event cycle latency assumptions for AMD Zen 2 CPI attribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LatencyConfig {
    pub l1_hit: f64,
    pub l2_hit: f64,
    pub l3_hit: f64,
    pub cross_ccx: f64,
    pub branch_mispredict: f64,
    pub l2_itlb_walk: f64,
    pub l2_dtlb_walk: f64,
    pub dram_fallback: f64,
    pub lock_floor: f64,
    pub stlf_penalty: f64,
    pub line_split_penalty: f64,
}

impl Default for LatencyConfig {
    fn default() -> Self {
        Self {
            l1_hit: 4.0,
            l2_hit: 12.0,
            l3_hit: 39.0,
            cross_ccx: 90.0,
            branch_mispredict: 17.0,
            l2_itlb_walk: 32.0,
            l2_dtlb_walk: 32.0,
            dram_fallback: 225.0,
            lock_floor: 20.0,
            stlf_penalty: 12.5,
            line_split_penalty: 1.0,
        }
    }
}

/// Evidence-gate thresholds for the diagnostic advisor engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvisorConfig {
    pub min_samples: u64,
    pub min_avg_c0_pct: f64,
    pub min_inst_per_sec: f64,
}

impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            min_samples: 10,
            min_avg_c0_pct: 10.0,
            min_inst_per_sec: 1.5e9,
        }
    }
}

/// Retiring estimation parameters when `ExactRetiring` is not active.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetiringConfig {
    pub uops_per_inst: f64,
}

impl Default for RetiringConfig {
    fn default() -> Self {
        Self {
            uops_per_inst: 1.15,
        }
    }
}

/// ETW / stack-sampling profiler defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerConfig {
    pub auto_start_etw: bool,
    pub sample_rate_khz: u32,
    pub max_nodes: usize,
    pub default_burst_duration_sec: u64,
}

impl Default for ProfilerConfig {
    fn default() -> Self {
        Self {
            auto_start_etw: true,
            sample_rate_khz: 1,
            max_nodes: 20_000,
            default_burst_duration_sec: 5,
        }
    }
}

/// Full `config.toml` configuration schema for `zen2top`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Zen2Config {
    pub cpu_model: String,
    pub base_mhz: f64,
    pub logical_cpus: usize,
    pub latencies: LatencyConfig,
    pub advisor: AdvisorConfig,
    pub retiring: RetiringConfig,
    pub profiler: ProfilerConfig,
    pub calibrated: bool,
    pub default_preset: String,
    pub default_packs: Vec<MetricPack>,
    pub module_min_mib: f64,
}

impl Default for Zen2Config {
    fn default() -> Self {
        Self {
            cpu_model: "Ryzen 5 3600X".to_string(),
            base_mhz: 3800.0,
            logical_cpus: 12,
            latencies: LatencyConfig::default(),
            advisor: AdvisorConfig::default(),
            retiring: RetiringConfig::default(),
            profiler: ProfilerConfig::default(),
            calibrated: false,
            default_preset: PresetId::KitchenSink.slug().to_string(),
            default_packs: PresetId::KitchenSink.packs().to_vec(),
            module_min_mib: 4.0,
        }
    }
}

impl Zen2Config {
    /// Validate configuration values, including programmatically constructed configurations.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.cpu_model.trim().is_empty(),
            "cpu_model must not be empty"
        );
        positive("base_mhz", self.base_mhz)?;
        ensure!(self.logical_cpus > 0, "logical_cpus must be positive");
        let l = &self.latencies;
        for (name, value) in [
            ("latencies.l1_hit", l.l1_hit),
            ("latencies.l2_hit", l.l2_hit),
            ("latencies.l3_hit", l.l3_hit),
            ("latencies.cross_ccx", l.cross_ccx),
            ("latencies.branch_mispredict", l.branch_mispredict),
            ("latencies.l2_itlb_walk", l.l2_itlb_walk),
            ("latencies.l2_dtlb_walk", l.l2_dtlb_walk),
            ("latencies.dram_fallback", l.dram_fallback),
            ("latencies.lock_floor", l.lock_floor),
            ("latencies.stlf_penalty", l.stlf_penalty),
            ("latencies.line_split_penalty", l.line_split_penalty),
        ] {
            positive(name, value)?;
        }
        ensure!(
            self.advisor.min_samples >= 10,
            "advisor.min_samples must be at least 10"
        );
        ensure!(
            (10.0..=100.0).contains(&self.advisor.min_avg_c0_pct),
            "advisor.min_avg_c0_pct must be between 10 and 100"
        );
        ensure!(
            self.advisor.min_inst_per_sec.is_finite() && self.advisor.min_inst_per_sec >= 1.5e9,
            "advisor.min_inst_per_sec must be finite and at least 1500000000"
        );
        positive("retiring.uops_per_inst", self.retiring.uops_per_inst)?;
        ensure!(
            self.profiler.sample_rate_khz > 0,
            "profiler.sample_rate_khz must be positive"
        );
        ensure!(
            self.profiler.max_nodes > 0,
            "profiler.max_nodes must be positive"
        );
        ensure!(
            (5..=10).contains(&self.profiler.default_burst_duration_sec),
            "profiler.default_burst_duration_sec must be between 5 and 10"
        );
        ensure!(
            self.module_min_mib.is_finite() && self.module_min_mib >= 0.0,
            "module_min_mib must be finite and nonnegative"
        );
        let plan = pack_core_pmcs(&self.default_packs).context("invalid default_packs")?;
        let label = plan.preset_slug.as_deref().unwrap_or("custom");
        ensure!(
            self.default_preset == label,
            "default_preset must describe default_packs (expected '{label}')"
        );
        Ok(())
    }

    /// Resolve the selected packs in order: explicit packs, explicit preset, configured defaults.
    /// Returns a deduplicated selection in canonical order; the plan derives its own preset label.
    pub fn resolve_default_packs(
        &self,
        preset: Option<&str>,
        packs: Option<&[MetricPack]>,
    ) -> anyhow::Result<Vec<MetricPack>> {
        self.validate()?;
        let selected = match (packs, preset) {
            (Some(packs), _) => packs,
            (None, Some(preset)) => resolve_preset(preset)
                .with_context(|| format!("unknown preset '{preset}'"))?
                .packs(),
            (None, None) => &self.default_packs,
        };
        Ok(pack_core_pmcs(selected)?.selected_packs)
    }
}

fn positive(name: &str, value: f64) -> anyhow::Result<()> {
    ensure!(
        value.is_finite() && value > 0.0,
        "{name} must be finite and positive"
    );
    Ok(())
}

/// Parse TOML, filling omitted fields with defaults. Explicit default_packs take precedence
/// over default_preset; derive the other field to keep the configuration consistent.
pub fn parse_config(input: &str) -> anyhow::Result<Zen2Config> {
    let raw: toml::Value = toml::from_str(input)?;
    let packs_explicit = raw.get("default_packs").is_some();
    let preset_explicit = raw.get("default_preset").is_some();
    let mut config: Zen2Config = raw.try_into()?;
    if preset_explicit {
        let preset = resolve_preset(&config.default_preset);
        ensure!(
            preset.is_some() || (packs_explicit && config.default_preset == "custom"),
            "unknown default_preset '{}'",
            config.default_preset
        );
        if !packs_explicit {
            config.default_packs = preset
                .context("default_preset requires default_packs")?
                .packs()
                .to_vec();
        }
    }
    let plan = pack_core_pmcs(&config.default_packs).context("invalid default_packs")?;
    config.default_preset = plan.preset_slug.unwrap_or_else(|| "custom".into());
    config.default_packs = plan.selected_packs;
    config.validate()?;
    Ok(config)
}

/// Serialize a `Zen2Config` to a pretty TOML string.
pub fn to_toml_string(config: &Zen2Config) -> anyhow::Result<String> {
    config.validate()?;
    Ok(toml::to_string_pretty(config)?)
}
