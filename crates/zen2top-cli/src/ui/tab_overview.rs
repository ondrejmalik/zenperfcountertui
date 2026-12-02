//! Tab 1: live throughput, exclusive CPI stack, trends and optional topology strip.

use crossterm::event::KeyEvent;
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::{
    metrics::{CpiStack, RingBuffer, SmtPairState, TierStall, SMT_IDLE_C0_PCT},
    packs::MetricPack,
};

use super::{
    app::{App, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false // 'c' is handled globally by App.
}

fn observed(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

fn number(value: Option<f64>, precision: usize, suffix: &str) -> String {
    observed(value).map_or_else(|| "N/A".into(), |v| format!("{v:.precision$}{suffix}"))
}

fn rate(value: Option<f64>) -> String {
    observed(value).map_or_else(
        || "N/A".into(),
        |v| {
            if v >= 1e9 {
                format!("{:.2}G", v / 1e9)
            } else if v >= 1e6 {
                format!("{:.2}M", v / 1e6)
            } else if v >= 1e3 {
                format!("{:.2}k", v / 1e3)
            } else {
                format!("{v:.0}")
            }
        },
    )
}

fn take(area: &mut Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let slice = Rect::new(area.x, area.y, area.width, height);
    area.y = area.y.saturating_add(height);
    area.height -= height;
    slice
}

fn text_line(frame: &mut Frame, area: Rect, line: Line<'_>) {
    if area.height > 0 && area.width > 0 {
        frame.render_widget(Paragraph::new(line).style(Theme::bg()), area);
    }
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let pmu = !app.no_pmu;
    let snap = &app.snapshot;
    let tp = &snap.core_metrics.throughput;
    let ret = &snap.core_metrics.retiring;
    let retiring = observed((pmu && ret.valid).then_some(ret.pct)).map_or_else(
        || "N/A".into(),
        |v| format!("{}{v:.1}%", if ret.exact { "" } else { "~" }),
    );
    let kpis = [
        (
            "IPC",
            number((pmu && tp.ipc_valid).then_some(tp.ipc), 2, ""),
        ),
        ("Retiring %", retiring),
        (
            "Inst/s",
            rate((pmu && tp.inst_per_sec_valid).then_some(tp.inst_per_sec)),
        ),
        (
            "Cyc/s",
            rate((pmu && tp.cyc_per_sec_valid).then_some(tp.cyc_per_sec)),
        ),
        ("Eff GHz", number(snap.eff_ghz.filter(|_| pmu), 2, "")),
    ];
    let mut rows = Vec::new();
    let mut spans = Vec::new();
    let mut used = 0;
    for (label, value) in kpis {
        let metric_width = label.len() + 1 + value.len();
        if used > 0 && used + 3 + metric_width > usize::from(area.width) {
            rows.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        let separator = if used == 0 { " " } else { " │ " };
        spans.push(Span::styled(format!("{separator}{label} "), Theme::dim()));
        spans.push(Span::styled(value, Theme::bright()));
        used += separator.chars().count() + metric_width;
    }
    rows.push(Line::from(spans));
    let kpi_height = rows.len().min(usize::from(area.height)) as u16;
    frame.render_widget(
        Paragraph::new(rows).style(Theme::bg()),
        take(&mut area, kpi_height),
    );
    render_h_rule(frame, take(&mut area, 1));
    render_stack(frame, take(&mut area, 3), &snap.core_metrics.cpi_stack, pmu);
    render_h_rule(frame, take(&mut area, 1));

    // Reserve room for the optional numeric strip without losing the main plots.
    let strip = if app.ccx_open {
        ccx_lines(app, area.width)
    } else {
        Vec::new()
    };
    let strip_height = (strip.len().min(usize::from(area.height.saturating_sub(4)))) as u16;
    let os_height = u16::from(area.height > strip_height + 3);
    let plot_height = area.height.saturating_sub(strip_height + os_height);
    render_trends(frame, take(&mut area, plot_height), app);
    if strip_height > 0 {
        frame.render_widget(
            Paragraph::new(strip).style(Theme::bg()),
            take(&mut area, strip_height),
        );
    }

    if os_height > 0 {
        let os = &snap.win32_etw;
        let available = |key: &str, value| {
            os.available_metrics
                .iter()
                .any(|k| k == key)
                .then_some(value)
        };
        let mut footer = format!(
            " {}Elapsed {} │ CPU usr {} / sys {} │ GPU {} │ C0 {}",
            if app.no_pmu {
                "No-PMU (Win32 only) │ "
            } else {
                ""
            },
            number(Some(snap.elapsed_sec), 1, "s"),
            number(available("cpu_usr_pct", os.cpu_usr_pct), 1, "%"),
            number(available("cpu_sys_pct", os.cpu_sys_pct), 1, "%"),
            number(os.gpu_3d_pct, 1, "%"),
            number(snap.avg_c0_pct.filter(|_| pmu), 1, "%"),
        );
        if let Some(diff) = &snap.baseline_diff {
            footer.push_str(&format!(
                " │ Base {}{}",
                diff.baseline_name,
                if diff.mux_diff_warning {
                    " MUX DIFF"
                } else {
                    ""
                }
            ));
        }
        text_line(
            frame,
            take(&mut area, os_height),
            Line::styled(footer, Theme::dim()),
        );
    }
}

fn tier_value(tier: &TierStall) -> Option<f64> {
    observed(tier.valid.then_some(tier.cpi))
}

fn group_sum(tiers: &[(&str, &TierStall)]) -> Option<f64> {
    let mut values = tiers.iter().filter_map(|(_, tier)| tier_value(tier));
    let first = values.next()?;
    observed(Some(values.fold(first, |sum, value| sum + value)))
}

fn render_stack(frame: &mut Frame, mut area: Rect, stack: &CpiStack, pmu: bool) {
    let flush = [
        ("Branch", &stack.branch),
        ("L2I", &stack.l2_ic),
        ("iTLB", &stack.l2_itlb),
    ];
    let mlp = [
        ("L2D", &stack.l2_dc),
        ("L3", &stack.l3_hit),
        ("DRAM", &stack.dram),
        ("dTLB", &stack.l2_dtlb),
    ];
    let actual = observed((pmu && stack.actual_cpi_valid).then_some(stack.actual_cpi));
    let flush_cpi = pmu.then(|| group_sum(&flush)).flatten();
    let mlp_cpi = pmu.then(|| group_sum(&mlp)).flatten();
    let modeled = if flush_cpi.is_some() || mlp_cpi.is_some() {
        observed(Some(flush_cpi.unwrap_or(0.0) + mlp_cpi.unwrap_or(0.0)))
    } else {
        None
    };
    let complete = pmu && stack.modeled_complete && modeled.is_some();
    let hidden = observed((complete && actual.is_some()).then_some(stack.hidden_ooo_mlp));
    let top = flush
        .iter()
        .chain(mlp.iter())
        .filter_map(|(name, tier)| tier_value(tier).map(|v| (*name, v)))
        .filter(|(_, v)| pmu && *v > 0.0)
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let partial = modeled.is_some() && !complete;
    let heading = if partial {
        " Exclusive CPI Stack (partial model)"
    } else {
        " Exclusive CPI Stack"
    };
    let title = match top {
        Some((name, value)) => {
            format!("{heading} │ Top modeled stall: {name} ~{value:.3} CPI")
        }
        None => heading.into(),
    };
    text_line(
        frame,
        take(&mut area, 1),
        Line::styled(title, Theme::bright()),
    );

    // Both rows have the same origin and absolute CPI/cell ratio. Never normalize each
    // independently: the longer row may be either measured or modeled.
    let scale = actual.unwrap_or(0.0).max(modeled.unwrap_or(0.0));
    let hidden_text = format!(" OoO/MLP hides {}", number(hidden, 2, ""));
    let model_text = format!(
        " Flush {} │ MLP {}{}",
        number(flush_cpi, 2, ""),
        number(mlp_cpi, 2, ""),
        if partial { " partial" } else { "" },
    );
    let suffix_width = hidden_text.chars().count().max(model_text.chars().count());
    let actual_label = number(actual, 2, "");
    let model_label = modeled.map_or_else(|| "N/A".into(), |v| format!("~{v:.2}"));
    let value_width = actual_label.len().max(model_label.len()).max(7);
    let prefix_width = 10 + value_width;
    // Reserve at least a few cells for the bar even on narrow terminals.
    let bar_width = usize::from(area.width)
        .saturating_sub(prefix_width + suffix_width)
        .max(4)
        .min(usize::from(area.width).saturating_sub(prefix_width));
    let cells = |value: f64| {
        if scale > 0.0 {
            ((value / scale) * bar_width as f64)
                .round()
                .clamp(0.0, bar_width as f64) as usize
        } else {
            0
        }
    };
    let actual_cells = cells(actual.unwrap_or(0.0));
    let actual_line = Line::from(vec![
        Span::styled(
            format!(" Actual  {actual_label:>value_width$} "),
            Theme::fg_style(),
        ),
        Span::styled("█".repeat(actual_cells), Theme::bright()),
        Span::styled(" ".repeat(bar_width - actual_cells), Theme::dim()),
        Span::styled(hidden_text, Theme::dim()),
    ]);
    text_line(frame, take(&mut area, 1), actual_line);

    let flush_cells = cells(flush_cpi.unwrap_or(0.0));
    let total_cells = cells(modeled.unwrap_or(0.0));
    let flush_cells = flush_cells.min(total_cells);
    let model_line = Line::from(vec![
        Span::styled(
            format!(" Modeled {model_label:>value_width$} "),
            Theme::fg_style(),
        ),
        Span::styled("█".repeat(flush_cells), Theme::cyan()),
        Span::styled("█".repeat(total_cells - flush_cells), Theme::yellow()),
        Span::styled(" ".repeat(bar_width - total_cells), Theme::dim()),
        Span::styled(" Flush ", Theme::cyan()),
        Span::styled(number(flush_cpi, 2, ""), Theme::fg_style()),
        Span::styled(" │ MLP ", Theme::yellow()),
        Span::styled(number(mlp_cpi, 2, ""), Theme::fg_style()),
        Span::styled(if partial { " partial" } else { "" }, Theme::dim()),
    ]);
    text_line(frame, take(&mut area, 1), model_line);
}

fn render_trends(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let half = area.width / 2;
    let left = Rect::new(area.x, area.y, half, area.height);
    let right = Rect::new(area.x + half, area.y, area.width - half, area.height);
    render_plot(frame, left, "IPC trend", &app.history.ipc, !app.no_pmu);
    let modeled = &app.history.modeled_cpi;
    if modeled.iter().any(|v| observed(v).is_some()) {
        render_plot(frame, right, "Modeled stall CPI", modeled, !app.no_pmu);
    } else {
        render_plot(
            frame,
            right,
            "Actual CPI (modeled stall unavailable)",
            &app.history.actual_cpi,
            !app.no_pmu,
        );
    }
}

/// Plot at the native 2x4 Braille dot resolution. One dot column per sample;
/// absent observations leave blank columns, including gaps between valid samples.
fn render_plot(frame: &mut Frame, mut area: Rect, title: &str, history: &RingBuffer, pmu: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let dot_width = usize::from(area.width) * 2;
    let skip = history.len().saturating_sub(dot_width);
    let samples: Vec<_> = history
        .iter()
        .skip(skip)
        .map(|v| if pmu { observed(v) } else { None })
        .collect();
    let max = samples.iter().flatten().copied().reduce(f64::max);
    let label = match max {
        Some(max) => format!(" {title}  0..{max:.2}"),
        None => format!(" {title}  N/A"),
    };
    text_line(frame, take(&mut area, 1), Line::styled(label, Theme::dim()));
    if area.height == 0 || max.is_none() {
        return;
    }
    let max = max.unwrap_or(0.0);
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    let dot_height = height * 4;
    let mut dots = vec![0u8; width * height];
    let offset = dot_width - samples.len();
    const BITS: [[u8; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];
    for (i, sample) in samples.into_iter().enumerate() {
        if let Some(value) = sample {
            let x = offset + i;
            let from_bottom = if max > 0.0 {
                ((value / max) * (dot_height - 1) as f64).round() as usize
            } else {
                0
            };
            let y = dot_height - 1 - from_bottom;
            dots[y / 4 * width + x / 2] |= BITS[x % 2][y % 4];
        }
    }
    let lines: Vec<Line<'_>> = dots
        .chunks_exact(width)
        .map(|row| {
            let line: String = row
                .iter()
                .map(|&bits| {
                    if bits == 0 {
                        ' '
                    } else {
                        char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ')
                    }
                })
                .collect();
            Line::styled(line, Theme::fg_style())
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

fn sibling(ipc: Option<f64>, c0: Option<f64>) -> Span<'static> {
    if observed(c0).is_some_and(|v| v < SMT_IDLE_C0_PCT) {
        Span::styled("idle", Theme::muted())
    } else {
        Span::styled(
            format!("{}({})", number(ipc, 2, ""), number(c0, 0, "%")),
            Theme::fg_style(),
        )
    }
}

fn ccx_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![Line::styled(" CCX / SMT Strip", Theme::bright())];
    if app.no_pmu {
        lines.push(Line::styled(
            " PMU disabled: CCX and SMT metrics N/A",
            Theme::dim(),
        ));
        return lines;
    }
    if app.snapshot.ccx_summary.is_empty() {
        lines.push(Line::styled(" CCX counters N/A", Theme::dim()));
    }
    for ccx in &app.snapshot.ccx_summary {
        let mut row = format!(
            " CCX{}  IPC {} │ GHz {} │ L3 Hit {} │ Lat {}",
            ccx.ccx_id,
            number(ccx.ipc, 2, ""),
            number(ccx.eff_ghz, 2, ""),
            number(ccx.l3_hit_pct, 1, "%"),
            number(ccx.l3_lat_ns, 1, " ns"),
        );
        if app.has_pack(MetricPack::DcDemand) {
            row.push_str(&format!(" │ DRAM {} MPKI", number(ccx.dram_mpki, 2, "")));
        }
        lines.push(Line::styled(row, Theme::fg_style()));
    }

    if app.snapshot.smt_pairs.is_empty() {
        lines.push(Line::styled(" SMT sibling counters N/A", Theme::dim()));
    }
    let mut spans = Vec::new();
    let mut used = 0;
    for pair in &app.snapshot.smt_pairs {
        let marker = if pair.state == SmtPairState::BothActive {
            Span::styled(" ⇄ ", Theme::yellow())
        } else {
            Span::styled(" │ ", Theme::muted())
        };
        let item = [
            Span::styled(format!(" P{} ", pair.core_index), Theme::dim()),
            sibling(pair.ipc_a, pair.c0_a),
            marker,
            sibling(pair.ipc_b, pair.c0_b),
        ];
        let item_width = item.iter().map(Span::width).sum::<usize>();
        if used > 0 && used + item_width > usize::from(width) {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        spans.extend(item);
        used += item_width;
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{
        app::{AppInit, TargetState},
        draw_ui,
    };
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        metrics::{CcxSummary, SmtPair},
        packs::PresetId,
    };

    fn app() -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Full.packs().to_vec(),
            no_pmu: false,
            interval_sec: 1,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        })
    }

    fn render_buf(app: &App, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn kpis_distinguish_zero_missing_exact_and_estimated() {
        let mut app = app();
        let metrics = &mut app.snapshot.core_metrics;
        metrics.throughput.ipc = 1.42;
        metrics.throughput.ipc_valid = true;
        metrics.throughput.inst_per_sec_valid = true; // measured zero
        metrics.throughput.cyc_per_sec = 2.5e9;
        metrics.throughput.cyc_per_sec_valid = true;
        metrics.retiring.pct = 27.2;
        metrics.retiring.valid = true;
        app.snapshot.eff_ghz = Some(4.2);
        let text = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(text.contains("IPC 1.42"));
        assert!(text.contains("Retiring % ~27.2%"));
        assert!(text.contains("Inst/s 0"));
        assert!(text.contains("Cyc/s 2.50G"));
        assert!(text.contains("Eff GHz 4.20"));
        app.snapshot.core_metrics.retiring.exact = true;
        assert!(rows(&render_buf(&app, 120, 24))
            .join("\n")
            .contains("Retiring % 27.2%"));
        app.snapshot.core_metrics.throughput.ipc_valid = false;
        assert!(rows(&render_buf(&app, 120, 24))
            .join("\n")
            .contains("IPC N/A"));
    }

    fn tier(cpi: f64) -> TierStall {
        TierStall {
            valid: true,
            cpi,
            ..TierStall::default()
        }
    }

    #[test]
    fn cpi_rows_share_scale_and_partial_data_do_not_claim_hidden_stalls() {
        let mut app = app();
        let stack = &mut app.snapshot.core_metrics.cpi_stack;
        stack.actual_cpi = 1.0;
        stack.actual_cpi_valid = true;
        stack.branch = tier(0.5);
        stack.dram = tier(1.5);
        stack.l2_ic = tier(0.0);
        stack.l2_itlb = tier(0.0);
        stack.l2_dc = tier(0.0);
        stack.l3_hit = tier(0.0);
        stack.l2_dtlb = tier(0.0);
        stack.modeled_complete = true;
        stack.hidden_ooo_mlp = 1.0;
        let buf = render_buf(&app, 120, 24);
        let text = rows(&buf);
        let actual = text
            .iter()
            .position(|row| row.starts_with(" Actual "))
            .unwrap();
        let modeled = actual + 1;
        let a = text[actual].matches('█').count();
        let m = text[modeled].matches('█').count();
        assert!(a > 0 && m.abs_diff(a * 2) <= 1);
        assert!(text[actual].contains("OoO/MLP hides 1.00"));
        assert!(text[modeled].contains("Flush 0.50 │ MLP 1.50"));
        let start = text[modeled].chars().position(|c| c == '█').unwrap() as u16;
        assert_eq!(buf[(start, modeled as u16)].fg, Theme::CYAN);
        assert_eq!(
            buf[(start + m as u16 - 1, modeled as u16)].fg,
            Theme::YELLOW
        );

        // The inverse case must leave the modeled row shorter on the same origin.
        app.snapshot.core_metrics.cpi_stack.actual_cpi = 4.0;
        app.snapshot.core_metrics.cpi_stack.hidden_ooo_mlp = 0.0;
        let text = rows(&render_buf(&app, 120, 24));
        let actual_cells = text[actual].matches('█').count();
        let model_cells = text[modeled].matches('█').count();
        assert!(model_cells > 0 && actual_cells.abs_diff(model_cells * 2) <= 1);
        assert_eq!(
            text[actual].chars().position(|c| c == '█'),
            text[modeled].chars().position(|c| c == '█')
        );

        app.snapshot.core_metrics.cpi_stack.modeled_complete = false;
        app.snapshot.core_metrics.cpi_stack.l2_ic = TierStall::default();
        let text = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(text.contains("OoO/MLP hides N/A"));
        assert!(text.contains("partial"));
    }

    #[test]
    fn braille_trends_use_observations_and_leave_missing_columns_blank() {
        let mut app = app();
        for history in [&mut app.history.ipc, &mut app.history.modeled_cpi] {
            history.push(1.0);
            history.push_observation(None);
            history.push_observation(None);
            history.push(0.0);
        }
        let buf = render_buf(&app, 120, 24);
        let text = rows(&buf);
        assert!(text
            .iter()
            .any(|r| r.contains("IPC trend") && r.contains("Modeled stall CPI")));
        for (start, end) in [(0, 60), (60, 120)] {
            let mut first = false;
            let mut last = false;
            for y in 0..24 {
                for x in start..end {
                    let c = buf[(x, y)].symbol().chars().next().unwrap();
                    if ('\u{2801}'..='\u{28ff}').contains(&c) {
                        let bits = c as u32 - 0x2800;
                        if x == end - 2 {
                            assert_eq!(bits & 0b10111000, 0, "missing right dot column");
                            first = true;
                        } else if x == end - 1 {
                            assert_eq!(bits & 0b01000111, 0, "missing left dot column");
                            last = true;
                        } else {
                            panic!("unexpected braille dot");
                        }
                    }
                }
            }
            assert!(first && last);
        }
    }

    #[test]
    fn incomplete_model_history_uses_explicit_actual_cpi_fallback() {
        let mut app = app();
        app.history.modeled_cpi.push_observation(None);
        app.history.actual_cpi.push(1.0);
        let text = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(text.contains("Actual CPI (modeled stall unavailable)"));
        assert!(text.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
    }

    #[test]
    fn global_toggle_renders_real_siblings_even_without_ccx_and_preserves_no_pmu() {
        let mut app = app();
        app.snapshot.smt_pairs = vec![
            SmtPair {
                core_index: 3,
                cpu_a: 1,
                cpu_b: 7,
                c0_a: Some(88.0),
                c0_b: Some(16.0),
                ipc_a: Some(1.42),
                ipc_b: Some(0.8),
                state: SmtPairState::BothActive,
            },
            SmtPair {
                core_index: 4,
                cpu_a: 2,
                cpu_b: 8,
                c0_a: Some(0.0),
                c0_b: None,
                ipc_a: None,
                ipc_b: None,
                state: SmtPairState::Unavailable,
            },
        ];
        let off = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(!off.contains("CCX / SMT Strip"));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let on = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(on.contains("CCX / SMT Strip"));
        assert!(on.contains("CCX counters N/A"));
        assert!(on.contains("P3 1.42(88%) ⇄ 0.80(16%)"));
        assert!(on.contains("P4 idle │ N/A(N/A)"));
        app.snapshot.ccx_summary.push(CcxSummary {
            ccx_id: 1,
            ipc: Some(1.1),
            dram_mpki: Some(2.2),
            ..CcxSummary::default()
        });
        let on = rows(&render_buf(&app, 120, 24)).join("\n");
        assert!(on.contains("CCX1  IPC 1.10"));
        assert!(on.contains("DRAM 2.20 MPKI"));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(!rows(&render_buf(&app, 120, 24))
            .join("\n")
            .contains("CCX / SMT Strip"));

        // The default empty snapshot has genuinely absent observations.
        let mut app = self::app();
        app.no_pmu = true;
        app.ccx_open = true;
        let text = rows(&render_buf(&app, 120, 24)).join("\n");
        for label in [
            "IPC N/A",
            "Retiring % N/A",
            "Inst/s N/A",
            "Cyc/s N/A",
            "Eff GHz N/A",
            "PMU disabled",
            "No-PMU",
        ] {
            assert!(text.contains(label), "missing {label}");
        }
        assert!(!text.contains('█'));
        assert!(!text.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
        // Small terminals must remain safe with the strip toggled.
        render_buf(&app, 40, 8);
    }
}
