//! Tab 9: legacy additive pressure beside independent pipeline observations.
use crossterm::event::KeyEvent;
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};
use zen2top_platform::core::{
    csv_parser::{checked_raw_count, CounterId},
    packs::MetricPack,
};

use super::{
    app::{App, WorkerCommand},
    braille::split_two_graphs,
    chrome::{render_h_rule, Theme},
    tab_pipeline::{available, format_num, format_pct, line, readings, take},
};

pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false
}

fn value_line(frame: &mut Frame, area: Rect, label: &str, value: &str, color: Color) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let gap = usize::from(area.width)
        .saturating_sub(label.chars().count() + value.chars().count())
        .max(1);
    line(
        frame,
        area,
        Line::from(vec![
            Span::styled(label.to_owned(), Theme::dim()),
            Span::raw(" ".repeat(gap)),
            Span::styled(
                value.to_owned(),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
        ]),
    );
}

fn explanation(frame: &mut Frame, area: Rect, text: String, color: Color) {
    if area.height > 0 && area.width > 0 {
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(color))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

fn fmt_cycles(value: Option<f64>) -> String {
    value.map_or_else(|| "N/A".into(), |v| format!("{v:.2}c"))
}

fn legacy(frame: &mut Frame, mut area: Rect, app: &App) {
    let c = &app.snapshot.core_metrics.cpi_stack;
    let valid = available(app);
    let measured = (valid && c.actual_cpi_valid).then_some(c.actual_cpi);
    let modeled = (valid && c.has_any_valid_tier()).then_some(c.modeled_cpi);
    let excess = measured
        .zip(modeled)
        .filter(|_| c.modeled_complete)
        .map(|(r, m)| (m - r).max(0.0));
    let ratio = format!("M{} vs R{}", fmt_cycles(modeled), fmt_cycles(measured));
    value_line(
        frame,
        take(&mut area, 1),
        "LEGACY ADDITIVE MODEL",
        &ratio,
        Theme::RED,
    );
    render_h_rule(frame, take(&mut area, 1));
    value_line(
        frame,
        take(&mut area, 1),
        if c.modeled_complete {
            "Modeled CPI (additive)"
        } else {
            "Modeled CPI (partial)"
        },
        &fmt_cycles(modeled),
        Theme::FG_BRIGHT,
    );
    value_line(
        frame,
        take(&mut area, 1),
        "Measured real CPI",
        &fmt_cycles(measured),
        Theme::CYAN,
    );
    let gap = excess.map_or_else(|| "N/A".into(), |v| format!("+{v:.2}c"));
    value_line(
        frame,
        take(&mut area, 1),
        "Aggregate model excess",
        &gap,
        Theme::RED,
    );
    let fetch = c.fetch_cpi;
    let data = c.mlp_cpi;
    let top = if modeled.is_some() && fetch + data > 0.0 {
        let (label, amount) = if fetch >= data {
            ("FETCH", fetch)
        } else {
            ("DATA", data)
        };
        format!("{label} {amount:.2}c")
    } else {
        "N/A".into()
    };
    value_line(
        frame,
        take(&mut area, 1),
        "Top fetch/data pressure",
        &top,
        Theme::YELLOW,
    );
    render_h_rule(frame, take(&mut area, 1));
    let text = if !c.modeled_complete || modeled.is_none() {
        "Partial or unavailable modeled pressure: no complete excess or overlap inference.".into()
    } else if let Some(gap) = excess {
        format!("Model excess {gap:.2}c compares priced events with real CPI. Overlap and latency assumptions may explain the gap; neither is measured by this subtraction.")
    } else {
        "Measured CPI unavailable: no model excess comparison.".into()
    };
    explanation(frame, area, text, Theme::YELLOW);
}

fn dram_ratio(app: &App) -> Option<(f64, f64)> {
    if !available(app)
        || !app.has_pack(MetricPack::DcDemand)
        || !app.has_pack(MetricPack::DcHwpf)
        || !app.has_pack(MetricPack::L2Hwpf)
    {
        return None;
    }
    let c = &app.snapshot.core_counters;
    if !c.has_counter(CounterId::DcDemDram)
        || !c.has_counter(CounterId::DcHwpfDram)
        || !c.has_counter(CounterId::L2PfDram)
    {
        return None;
    }
    let dem = checked_raw_count(c.dc_dem_dram).ok()? as f64;
    let pf = checked_raw_count(c.dc_hwpf_dram).ok()? as f64
        + checked_raw_count(c.l2_pf_dram).ok()? as f64;
    let sum = dem + pf;
    (sum > 0.0).then(|| (dem * 100.0 / sum, pf * 100.0 / sum))
}

fn two_layer(frame: &mut Frame, mut area: Rect, app: &App) {
    let rows = readings(app);
    let t = app.snapshot.core_metrics.throughput;
    let cpi = (available(app) && t.actual_cpi_valid).then_some(t.actual_cpi);
    let ratio = format!("CPI {} | FE {}", format_num(cpi), format_pct(rows[0].value));
    let bounds = match (rows[1].value, rows[2].value) {
        (Some(lo), Some(hi)) => format!("{lo:.1}–{hi:.1}% cyc"),
        (Some(lo), None) => format!("≥{lo:.1}% cyc"),
        (None, Some(hi)) => format!("≤{hi:.1}% cyc"),
        _ => "N/A".into(),
    };
    value_line(
        frame,
        take(&mut area, 1),
        "NEW TWO-LAYER MODEL",
        &ratio,
        Theme::GREEN,
    );
    render_h_rule(frame, take(&mut area, 1));
    value_line(
        frame,
        take(&mut area, 1),
        "FE queue empty (A9)",
        &format_pct(rows[0].value),
        Theme::YELLOW,
    );
    value_line(
        frame,
        take(&mut area, 1),
        "BE partial observed bounds",
        &bounds,
        Theme::RED,
    );
    let spec = rows[3]
        .value
        .map_or_else(|| "N/A".into(), |v| format!("{v:.1}% ops"));
    value_line(
        frame,
        take(&mut area, 1),
        "SPEC ops proxy",
        &spec,
        Theme::MAGENTA,
    );
    let pf = dram_ratio(app).map_or_else(
        || "N/A".into(),
        |(d, p)| format!("{d:.0}% Dem / {p:.0}% HWPF"),
    );
    value_line(frame, take(&mut area, 1), "DRAM PF ratio", &pf, Theme::CYAN);
    render_h_rule(frame, take(&mut area, 1));
    let report = &app.snapshot.advisor;
    let text = if available(app) && report.evidence_gate_passed && !report.verdict_label.is_empty()
    {
        format!("{} · Proof: {}", report.verdict_label, report.proof)
    } else {
        "Measured stalls and modeled source pressure complement each other; no exclusive slot partition or complete backend estimate.".into()
    };
    explanation(frame, area, text, Theme::GREEN);
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            "OLD VS NEW  │  Same sample, different questions",
            Theme::bright(),
        ),
    );
    line(frame, take(&mut area, 1), Line::styled("Modeled source pressure (cycles/instruction) vs independent cycle and operation proxies.", Theme::dim()));
    if area.width >= 92 {
        let (left, right) = split_two_graphs(frame, area);
        legacy(frame, left, app);
        two_layer(frame, right, app);
    } else {
        // At narrow widths stack the two panels, preserving both titles.
        let top = area.height.div_ceil(2);
        legacy(frame, take(&mut area, top), app);
        two_layer(frame, area, app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        metrics::{PipelineStalls, TierStall},
        packs::PresetId,
    };

    fn fixture() -> App {
        let mut a = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::KitchenSink.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let m = &mut a.snapshot.core_metrics;
        m.cpi_stack.actual_cpi = 1.42;
        m.cpi_stack.actual_cpi_valid = true;
        m.cpi_stack.modeled_cpi = 2.72;
        m.cpi_stack.modeled_complete = true;
        m.cpi_stack.fetch_cpi = 2.0;
        m.cpi_stack.mlp_cpi = 0.72;
        m.cpi_stack.l2_ic = TierStall {
            valid: true,
            cpi: 2.0,
            ..Default::default()
        };
        m.throughput.actual_cpi_valid = true;
        m.throughput.actual_cpi = 1.42;
        m.pipeline_stalls = PipelineStalls {
            frontend_pct: Some(44.0),
            backend_lower_pct: Some(29.0),
            backend_upper_pct: Some(48.0),
            speculation_ops_pct: Some(13.0),
            ..Default::default()
        };
        a
    }

    fn snapshot(a: &App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), a)).unwrap();
        let b = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn comparison_wide_snapshot_shows_both_models_on_same_row() {
        let a = fixture();
        let lines = snapshot(&a, 140, 43);
        assert!(
            lines[2].contains("LEGACY ADDITIVE MODEL") && lines[2].contains("NEW TWO-LAYER MODEL"),
            "{lines:#?}"
        );
        let text = lines.join("\n");
        for label in [
            "2.72c",
            "1.42c",
            "+1.30c",
            "44.0%",
            "29.0–48.0% cyc",
            "13.0% ops",
            "DRAM PF ratio",
        ] {
            assert!(text.contains(label), "missing {label}:\n{text}");
        }
    }

    #[test]
    fn comparison_narrow_snapshot_stacks_and_does_not_invent_complete_model_excess() {
        let mut a = fixture();
        a.snapshot.core_metrics.cpi_stack.modeled_complete = false;
        a.snapshot.core_metrics.pipeline_stalls.backend_upper_pct = None;
        let text = snapshot(&a, 56, 20).join("\n");
        assert!(
            text.contains("LEGACY ADDITIVE MODEL") && text.contains("NEW TWO-LAYER MODEL"),
            "{text}"
        );
        assert!(
            text.contains("Modeled CPI (partial)") && !text.contains("+1.30c"),
            "{text}"
        );
        assert!(text.contains("≥29.0% cyc"), "{text}");
    }
}
