//! Tab 5: evidence-gated diagnostic findings and their supporting explanations.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::diagnostics::{
    Confidence, DiagnosticReport, EstGain, Finding, Severity,
};

use super::{
    app::{App, Tab, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

fn report_available(report: &DiagnosticReport) -> bool {
    report.ready
        && report.evidence_gate_passed
        && !report.verdict_label.trim().is_empty()
        && !report.proof.trim().is_empty()
}

fn selection(app: &App) -> Option<usize> {
    let report = &app.snapshot.advisor;
    if report_available(report) && !report.findings.is_empty() {
        Some(app.selected_row.min(report.findings.len() - 1))
    } else {
        None
    }
}

fn jump_tab(finding: &Finding) -> Option<Tab> {
    Tab::ALL
        .into_iter()
        .find(|tab| tab.number() == finding.jump_tab)
}

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            app.selected_row = selection(app).map_or(0, |idx| {
                (idx + 1).min(app.snapshot.advisor.findings.len() - 1)
            });
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected_row = selection(app).map_or(0, |idx| idx.saturating_sub(1));
        }
        KeyCode::Enter => {
            if let Some(idx) = selection(app) {
                app.selected_row = idx;
                if let Some(tab) = jump_tab(&app.snapshot.advisor.findings[idx])
                    .filter(|tab| *tab != app.active_tab)
                {
                    app.active_tab = tab;
                    app.selected_row = 0;
                }
            } else {
                app.selected_row = 0;
            }
        }
        _ => return false,
    }
    true
}

fn take_rows(area: &mut Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let slice = Rect::new(area.x, area.y, area.width, height);
    area.y += height;
    area.height -= height;
    slice
}

fn draw_lines(frame: &mut Frame, area: Rect, lines: Vec<Line<'_>>) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

// Wrap the few prose lines ourselves so the selected row and the omission
// markers have exact layout budgets. Preserve complete graphemes in long words.
fn wrap_line(line: Line<'_>, width: u16) -> Vec<Line<'_>> {
    let width = usize::from(width);
    if width == 0 {
        return Vec::new();
    }
    if line.width() <= width {
        return vec![line];
    }
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for word in line.to_string().split_whitespace() {
        let word_width = Span::raw(word).width();
        if used > 0 && used + 1 + word_width > width {
            rows.push(Line::raw(std::mem::take(&mut row)));
            used = 0;
        }
        if word_width <= width {
            if used > 0 {
                row.push(' ');
                used += 1;
            }
            row.push_str(word);
            used += word_width;
        } else {
            for grapheme in Span::raw(word).styled_graphemes(Style::default()) {
                let symbol_width = Span::raw(grapheme.symbol).width();
                if used + symbol_width > width && used > 0 {
                    rows.push(Line::raw(std::mem::take(&mut row)));
                    used = 0;
                }
                if symbol_width <= width {
                    row.push_str(grapheme.symbol);
                    used += symbol_width;
                } else {
                    row.push('…');
                    used += 1;
                }
            }
        }
    }
    if !row.is_empty() {
        rows.push(Line::raw(row));
    }
    rows
}

fn fit_rows<'a>(
    mut lines: Vec<Line<'a>>,
    height: u16,
    width: u16,
    hint: &'static str,
) -> Vec<Line<'a>> {
    let height = usize::from(height);
    if lines.len() <= height {
        return lines;
    }
    if height == 0 {
        return Vec::new();
    }
    if height == 1 {
        let mut prefix = String::new();
        let mut used = 0;
        for grapheme in lines[0].styled_graphemes(Style::default()) {
            let size = Span::raw(grapheme.symbol).width();
            if used + size >= usize::from(width) {
                break;
            }
            prefix.push_str(grapheme.symbol);
            used += size;
        }
        prefix.push('…');
        return vec![Line::raw(prefix)];
    }
    lines.truncate(height - 1);
    lines.push(Line::styled(hint, Theme::dim()));
    lines
}

fn labelled<'a>(label: &'static str, text: impl Into<std::borrow::Cow<'a, str>>) -> Line<'a> {
    Line::from(vec![Span::styled(label, Theme::dim()), Span::raw(text)])
}

fn severity(severity: Severity) -> (&'static str, Style) {
    match severity {
        Severity::Hi => ("HI", Theme::red()),
        Severity::Md => ("MD", Theme::yellow()),
        Severity::Lo => ("LO", Theme::fg_style()),
        Severity::Info => ("INFO", Theme::dim()),
    }
}

fn finding_row<'a>(finding: &'a Finding, proof: &str, selected: bool) -> Line<'a> {
    let (level, color) = severity(finding.severity);
    let marker = if selected { " > " } else { "   " };
    let primary = if finding.is_primary_anchor { ">> " } else { "" };
    let mut spans = vec![
        Span::raw(marker),
        Span::styled(format!("{level:<4} "), color),
        Span::raw(finding.scope.label()),
        Span::raw(format!(" {primary}{}", finding.title)),
    ];
    // The primary winning evidence is already above the list.
    if !finding.key_metric.is_empty() && !proof.contains(&finding.key_metric) {
        spans.push(Span::raw(format!(" — {}", finding.key_metric)));
    }
    let style = if selected {
        Theme::selected()
    } else if finding.is_primary_anchor {
        Theme::row_hi()
    } else {
        Theme::fg_style()
    };
    Line::from(spans).style(style)
}

fn finding_details<'a>(finding: &'a Finding, proof: &str) -> Vec<Line<'a>> {
    let confidence = match finding.confidence {
        Confidence::High => "High",
        Confidence::Med => "Medium",
        Confidence::Low => "Low",
    };
    let gain = match &finding.est_gain {
        EstGain::Numeric { detail, .. } | EstGain::Clock { detail, .. } => detail.clone(),
        EstGain::Qualitative { label, detail } => {
            if detail.is_empty() || detail == proof {
                label.clone()
            } else {
                format!("{label} — {detail}")
            }
        }
    };
    let jump = jump_tab(finding).map_or_else(
        || "No linked tab".to_string(),
        |tab| {
            if tab == Tab::Advisor {
                "Linked tab: 5 Advisor (current)".to_string()
            } else {
                format!("Enter → {} {}", tab.number(), tab.label())
            }
        },
    );
    let mut lines = vec![
        labelled(" Confidence: ", format!("{confidence}  │  {jump}")),
        labelled(" Est. Gain: ", gain),
        labelled(
            " Why: ",
            if finding.why == proof {
                "See Proof above."
            } else {
                finding.why.as_str()
            },
        ),
        labelled(" Action: ", finding.action.as_str()),
        labelled(" Cascade: ", finding.cascade.as_str()),
    ];
    if let Some(note) = &finding.profiler_note {
        lines.push(labelled(" Profiler: ", note.as_str()));
    }
    lines
}

fn healthy_line(report: &DiagnosticReport) -> Line<'_> {
    let mut spans = vec![Span::styled(
        format!(" Verified Healthy ({}): ", report.verified_healthy.len()),
        Theme::bright(),
    )];
    if report.verified_healthy.is_empty() {
        spans.push(Span::styled("No checks verified", Theme::dim()));
    }
    for (idx, check) in report.verified_healthy.iter().enumerate() {
        if idx != 0 {
            spans.push(Span::styled("  │  ", Theme::dim()));
        }
        spans.push(Span::raw(check.label.as_str()));
        if !check.observed_summary.is_empty() {
            spans.push(Span::raw(format!(" ({})", check.observed_summary)));
        }
    }
    Line::from(spans)
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let report = &app.snapshot.advisor;
    let available = report_available(report);
    let (verdict, proof) = if available {
        (report.verdict_label.as_str(), report.proof.clone())
    } else if !report.evidence_gate_passed && !report.evidence_gate_reason.is_empty() {
        (
            "Insufficient Data",
            if report.proof.is_empty() {
                report.evidence_gate_reason.clone()
            } else {
                report.proof.clone()
            },
        )
    } else {
        (
            "Collecting baseline evidence...",
            format!(
                "Evidence gate requires at least {} samples and active load.",
                app.config.advisor.min_samples.max(10)
            ),
        )
    };

    let header = Line::from(vec![
        Span::styled(" Advisor", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(verdict, Theme::bright()),
    ]);
    draw_lines(frame, take_rows(&mut area, 1), vec![header]);
    let proof_lines = wrap_line(labelled(" Proof: ", proof.as_str()), area.width);
    // Reserve room for a selected finding even when the proof wraps in a short terminal.
    let proof_limit = if available && !report.findings.is_empty() && area.height > 1 {
        (area.height - 1).min(5)
    } else if !available && area.height > 1 {
        area.height - 1
    } else {
        area.height
    };
    let proof_rows = proof_lines.len().min(usize::from(proof_limit)) as u16;
    let proof_lines = fit_rows(
        proof_lines,
        proof_rows,
        area.width,
        " … More proof; enlarge terminal",
    );
    draw_lines(frame, take_rows(&mut area, proof_rows), proof_lines);
    if !available {
        if area.height > 0 {
            let pending = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
            draw_lines(
                frame,
                pending,
                vec![Line::styled(
                    " Verified Healthy: pending evidence gate",
                    Theme::dim(),
                )],
            );
        }
        return;
    }

    if area.height >= 8 {
        render_h_rule(frame, take_rows(&mut area, 1));
    }

    let healthy = wrap_line(healthy_line(report), area.width);
    let healthy_rows = if area.height >= 3 || report.findings.is_empty() {
        (healthy.len().min(3) as u16)
            .max(1)
            .min((area.height / 3).max(1))
    } else {
        0
    };
    let finding_height = area.height.saturating_sub(healthy_rows);
    if let Some(selected) = selection(app) {
        if finding_height > 0 {
            let details: Vec<_> = finding_details(&report.findings[selected], &proof)
                .into_iter()
                .flat_map(|line| wrap_line(line, area.width))
                .collect();
            let detail_rows = details.len();
            // Always retain one visible finding row, and reserve the rest for its explanation.
            let list_rows = finding_height
                .saturating_sub(detail_rows.min(usize::from(u16::MAX)) as u16)
                .max(1)
                .min(report.findings.len().min(usize::from(u16::MAX)) as u16);
            let list_len = usize::from(list_rows);
            let start = selected
                .saturating_sub(list_len - 1)
                .min(report.findings.len().saturating_sub(list_len));
            // Keep the primary explanation accessible and visible when the
            // list scrolls, whenever the terminal can show two findings.
            let pinned = start > 0 && list_len > 1 && report.findings[0].is_primary_anchor;
            let (start, list_len) = if pinned {
                (start + 1, list_len - 1)
            } else {
                (start, list_len)
            };
            let mut rows = Vec::new();
            if pinned {
                rows.push(finding_row(&report.findings[0], &proof, false));
            }
            rows.extend(
                report.findings[start..start + list_len]
                    .iter()
                    .enumerate()
                    .map(|(idx, finding)| finding_row(finding, &proof, idx + start == selected)),
            );
            draw_lines(frame, take_rows(&mut area, list_rows), rows);
            let detail_height = finding_height - list_rows;
            let details = fit_rows(
                details,
                detail_height,
                area.width,
                " … More finding details; enlarge terminal",
            );
            draw_lines(frame, take_rows(&mut area, detail_height), details);
        }
    } else if finding_height > 0 {
        draw_lines(
            frame,
            take_rows(&mut area, 1),
            vec![Line::styled(
                " No findings reported for this window.",
                Theme::dim(),
            )],
        );
    }

    if healthy_rows > 0 {
        // Anchor the strip to the bottom, regardless of how many findings exist.
        let bottom = Rect::new(
            area.x,
            area.y + area.height.saturating_sub(healthy_rows),
            area.width,
            healthy_rows.min(area.height),
        );
        let healthy = fit_rows(
            healthy,
            healthy_rows,
            area.width,
            " … More verified checks; enlarge terminal",
        );
        draw_lines(frame, bottom, healthy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        diagnostics::{ActionScope, HealthyCheck},
    };

    fn app() -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: Vec::new(),
            no_pmu: true,
            interval_sec: 1,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        app.active_tab = Tab::Advisor;
        app.snapshot.advisor = DiagnosticReport {
            ready: true,
            evidence_gate_passed: true,
            verdict_label: "Translation bottleneck".into(),
            proof: "1.40 MPKI; Ret ~24%".into(),
            findings: (0..9)
                .map(|idx| Finding {
                    title: format!("Finding {idx}"),
                    key_metric: format!("{idx} walks"),
                    why: "Measured page walks".into(),
                    action: "Inspect page backing".into(),
                    cascade: "Fewer translation stalls".into(),
                    confidence: Confidence::High,
                    est_gain: EstGain::Qualitative {
                        label: "Tail latency".into(),
                        detail: "No numeric IPC estimate".into(),
                    },
                    severity: Severity::Hi,
                    scope: [
                        ActionScope::OsTui,
                        ActionScope::HwBios,
                        ActionScope::CodeBuild,
                    ][idx % 3],
                    is_primary_anchor: idx == 0,
                    jump_tab: if idx == 8 { 7 } else { 3 },
                    ..Finding::default()
                })
                .collect(),
            verified_healthy: vec![HealthyCheck {
                label: "Branches".into(),
                observed_summary: "0.4 MPKI".into(),
                ..HealthyCheck::default()
            }],
            ..DiagnosticReport::default()
        };
        app
    }

    fn render_text(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(app: &mut App, code: KeyCode) {
        assert!(app
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
            .is_empty());
    }

    #[test]
    fn report_renders_verdict_proof_scopes_explanation_and_healthy_checks() {
        let app = app();
        let text = render_text(&app, 120, 24);
        for expected in [
            "Translation bottleneck",
            "Proof: 1.40 MPKI; Ret ~24%",
            "[OS / TUI]",
            "[HW / BIOS]",
            "[Code / Build]",
            "HI",
            ">> Finding 0",
            "Confidence: High",
            "Enter → 3 TLB",
            "Est. Gain: Tail latency — No numeric IPC estimate",
            "Why: Measured page walks",
            "Action: Inspect page backing",
            "Cascade: Fewer translation stalls",
            "Verified Healthy (1): Branches (0.4 MPKI)",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }

    #[test]
    fn gate_failure_hides_stale_findings_and_prevents_jump() {
        let mut app = app();
        app.snapshot.advisor.evidence_gate_passed = false;
        app.snapshot.advisor.evidence_gate_reason = "Waiting for samples".into();
        app.snapshot.advisor.proof = "Waiting for samples".into();
        let text = render_text(&app, 100, 16);
        assert!(text.contains("Insufficient Data"));
        assert!(text.contains("Proof: Waiting for samples"));
        assert!(!text.contains("Finding"));
        assert!(text.contains("Verified Healthy: pending evidence gate"));
        assert!(!text.contains("Branches"));
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.selected_row, 0);
        assert_eq!(app.active_tab, Tab::Advisor);
    }

    #[test]
    fn navigation_scrolls_and_clamps_to_current_findings() {
        let mut app = app();
        for _ in 0..15 {
            key(&mut app, KeyCode::Down);
        }
        assert_eq!(app.selected_row, 8);
        let short = render_text(&app, 80, 5);
        assert!(
            short.contains(" > HI   [Code / Build] Finding 8"),
            "{short}"
        );
        let normal = render_text(&app, 80, 24);
        assert!(normal.contains(">> Finding 0"), "{normal}");
        assert!(
            normal.contains(" > HI   [Code / Build] Finding 8"),
            "{normal}"
        );
        key(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected_row, 7);
        key(&mut app, KeyCode::Char('j'));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Profiler);
        assert_eq!(app.selected_row, 0);

        app.active_tab = Tab::Advisor;
        app.selected_row = usize::MAX;
        app.snapshot.advisor.findings.truncate(2);
        let text = render_text(&app, 80, 5);
        assert!(text.contains(" > HI   [HW / BIOS] Finding 1"), "{text}");
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Tlb);
        assert_eq!(app.selected_row, 0);
    }

    #[test]
    fn invalid_jump_empty_report_and_tiny_area_are_safe() {
        let mut app = app();
        app.snapshot.advisor.findings[0].jump_tab = 99;
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Advisor);
        assert!(render_text(&app, 100, 20).contains("No linked tab"));
        app.snapshot.advisor.findings.clear();
        app.snapshot.advisor.verified_healthy.clear();
        let text = render_text(&app, 100, 20);
        assert!(text.contains("No findings reported"));
        assert!(text.contains("No checks verified"));
        key(&mut app, KeyCode::Up);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Advisor);
        let _ = render_text(&app, 1, 1);
    }

    #[test]
    fn constrained_detail_and_healthy_strips_disclose_omissions() {
        let mut app = app();
        app.snapshot.advisor.findings[0].why = "Observed repeated measured stalls. ".repeat(45);
        app.snapshot.advisor.verified_healthy = (0..20)
            .map(|idx| HealthyCheck {
                label: format!("Verified test {idx}"),
                observed_summary: "Measured 0.4 MPKI".into(),
                ..HealthyCheck::default()
            })
            .collect();
        let text = render_text(&app, 80, 24);
        assert!(text.contains(" > HI   [OS / TUI] >> Finding 0"));
        assert!(text.contains("Enter → 3 TLB"));
        assert!(text.contains("More finding details"), "{text}");
        assert!(text.contains("Verified Healthy (20)"), "{text}");
        assert!(text.contains("More verified checks"), "{text}");
    }

    #[test]
    fn linked_advisor_tab_preserves_selection() {
        let mut app = app();
        app.selected_row = 2;
        app.snapshot.advisor.findings[2].jump_tab = 5;
        assert!(render_text(&app, 100, 24).contains("Linked tab: 5 Advisor (current)"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Advisor);
        assert_eq!(app.selected_row, 2);
    }
}
