//! Tab 6: evidence-gated diagnostic findings and their supporting explanations.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Alignment, Constraint, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table},
    Frame,
};
use zen2top_platform::core::diagnostics::{
    ActionScope, Confidence, DiagnosticReport, EstGain, Finding, Severity,
};

use super::text_arena::{text, with_text_arena};
use bumpalo::{collections::String as BumpString, Bump};

use super::{
    app::{App, Tab, WorkerCommand},
    chrome::{format_plan_top_bar_label, render_h_rule, Theme},
};

pub(super) fn report_available(report: &DiagnosticReport) -> bool {
    report.ready
        && report.evidence_gate_passed
        && !report.verdict_label.trim().is_empty()
        && !report.proof.trim().is_empty()
}

pub(super) fn selection(app: &App) -> Option<usize> {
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
pub(super) fn wrap_line<'a>(arena: &'a Bump, line: Line<'a>, width: u16) -> Vec<Line<'a>> {
    let width = usize::from(width);
    if width == 0 {
        return Vec::new();
    }
    if line.width() <= width {
        return vec![line];
    }
    let mut rows = Vec::new();
    let mut row = BumpString::new_in(arena);
    let mut used = 0;
    for word in text!(arena, "{line}").split_whitespace() {
        let word_width = Span::raw(word).width();
        if used > 0 && used + 1 + word_width > width {
            rows.push(Line::raw(
                std::mem::replace(&mut row, BumpString::new_in(arena)).into_bump_str() as &str,
            ));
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
                    rows.push(Line::raw(
                        std::mem::replace(&mut row, BumpString::new_in(arena)).into_bump_str()
                            as &str,
                    ));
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
        rows.push(Line::raw(row.into_bump_str() as &str));
    }
    rows
}

fn fit_rows<'a>(
    arena: &'a Bump,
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
        let mut prefix = BumpString::new_in(arena);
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
        return vec![Line::raw(prefix.into_bump_str() as &str)];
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
        Severity::Lo => ("LO", Theme::cyan()),
        Severity::Info => ("INFO", Theme::dim()),
    }
}

fn scope_style(scope: ActionScope) -> Style {
    match scope {
        ActionScope::OsTui | ActionScope::OsHw => Theme::cyan(),
        ActionScope::HwBios | ActionScope::HwCode => Theme::yellow(),
        ActionScope::CodeBuild | ActionScope::CodeOs => Style::default().fg(Theme::MAGENTA),
    }
}

fn verdict_style(report: &DiagnosticReport, available: bool) -> Style {
    if !available {
        return Theme::dim();
    }
    if report.findings.is_empty()
        || report.verdict_id.contains("healthy")
        || report.verdict_id.contains("core_exec")
    {
        Theme::green()
    } else if report.findings.iter().any(|f| f.severity == Severity::Hi) {
        Theme::red()
    } else {
        Theme::yellow()
    }
}

pub(super) fn finding_row<'a>(
    arena: &'a Bump,
    finding: &'a Finding,
    proof: &str,
    selected: bool,
) -> Line<'a> {
    let (level, color) = severity(finding.severity);
    let marker = if selected { " > " } else { "   " };
    let primary = if finding.is_primary_anchor { ">> " } else { "" };
    if selected {
        let suffix = if !finding.key_metric.is_empty() && !proof.contains(&finding.key_metric) {
            text!(arena, " — {}", finding.key_metric)
        } else {
            ""
        };
        let text = text!(
            arena,
            "{marker}{level:<4} {} {primary}{}{suffix}",
            finding.scope.label(),
            finding.title
        );
        return Line::from(Span::styled(text, Theme::selected()));
    }
    let mut spans = vec![
        Span::styled(marker, Theme::dim()),
        Span::styled(text!(arena, "{level:<4} "), color),
        Span::styled(finding.scope.label(), scope_style(finding.scope)),
        Span::styled(
            text!(arena, " {primary}{}", finding.title),
            if finding.is_primary_anchor {
                Theme::bright()
            } else {
                Theme::fg_style()
            },
        ),
    ];
    // The primary winning evidence is already above the list.
    if !finding.key_metric.is_empty() && !proof.contains(&finding.key_metric) {
        spans.push(Span::styled(
            text!(arena, " — {}", finding.key_metric),
            Theme::dim(),
        ));
    }
    let style = if finding.is_primary_anchor {
        Theme::row_hi()
    } else {
        Theme::fg_style()
    };
    Line::from(spans).style(style)
}

pub(super) fn finding_details<'a>(
    arena: &'a Bump,
    finding: &'a Finding,
    proof: &str,
) -> Vec<Line<'a>> {
    let confidence = match finding.confidence {
        Confidence::High => "High",
        Confidence::Med => "Medium",
        Confidence::Low => "Low",
    };
    let gain = match &finding.est_gain {
        EstGain::Numeric { detail, .. } | EstGain::Clock { detail, .. } => detail.as_str(),
        EstGain::Qualitative { label, detail } => {
            if detail.is_empty() || detail == proof {
                label.as_str()
            } else {
                text!(arena, "{label} — {detail}")
            }
        }
    };
    let jump = jump_tab(finding).map_or("No linked tab", |tab| {
        if tab == Tab::Advisor {
            "Linked tab: 6 Advisor (current)"
        } else {
            text!(arena, "Enter → {} {}", tab.number(), tab.label())
        }
    });
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" Confidence: ", Theme::dim()),
            Span::styled(confidence, Theme::bright()),
            Span::styled("  │  ", Theme::muted()),
            Span::styled(jump, Theme::cyan()),
        ]),
        Line::from(vec![
            Span::styled(" Est. Gain: ", Theme::dim()),
            Span::styled(gain, Theme::green()),
        ]),
        labelled(
            " Why: ",
            if finding.why == proof {
                "See Proof above."
            } else {
                finding.why.as_str()
            },
        ),
        Line::from(vec![
            Span::styled(" Action: ", Theme::dim()),
            Span::styled(finding.action.as_str(), Theme::fg_style()),
        ]),
        labelled(" Cascade: ", finding.cascade.as_str()),
    ];
    if let Some(note) = &finding.profiler_note {
        lines.push(labelled(" Profiler: ", note.as_str()));
    }
    lines
}

/// Builds color-preserving multi-line Verified Healthy rows matching the prototype:
/// dim header `Verified Healthy (N cleared):`, followed by crisp `✓ Label (metric)`
/// entries wrapped on whole-item boundaries (never stripping colors or splitting items).
pub(super) fn healthy_panel_lines<'a>(
    arena: &'a Bump,
    report: &'a DiagnosticReport,
    width: u16,
    max_lines: usize,
) -> Vec<Line<'a>> {
    let w = usize::from(width);
    if w == 0 || max_lines == 0 {
        return Vec::new();
    }
    let count = report.verified_healthy.len();
    let header_text = if count == 0 {
        " Verified Healthy (0): No checks verified"
    } else {
        text!(arena, " Verified Healthy ({count}) cleared:")
    };
    let mut lines = vec![Line::styled(header_text, Theme::dim())];
    if count == 0 || max_lines == 1 {
        return lines;
    }

    let mut cur_spans: Vec<Span<'a>> = vec![Span::raw(" ")];
    let mut cur_w: usize = 1;
    let mut overflowed = false;

    for check in &report.verified_healthy {
        let label = check.label.as_str();
        let metric = if check.observed_summary.is_empty() {
            ""
        } else {
            text!(arena, " ({})", check.observed_summary)
        };
        let item_w = 2 + label.chars().count() + metric.chars().count(); // "✓ " + label + metric
        let gap_w = if cur_w > 1 { 3 } else { 0 };

        if cur_w > 1 && cur_w + gap_w + item_w > w {
            if lines.len() + 1 >= max_lines {
                overflowed = true;
                break;
            }
            lines.push(Line::from(std::mem::take(&mut cur_spans)));
            cur_spans.push(Span::raw(" "));
            cur_w = 1;
        }
        if cur_w > 1 {
            cur_spans.push(Span::raw("   "));
            cur_w += 3;
        }
        cur_spans.push(Span::styled("✓ ", Theme::green()));
        cur_spans.push(Span::styled(label, Theme::bright()));
        if !metric.is_empty() {
            cur_spans.push(Span::styled(metric, Theme::dim()));
        }
        cur_w += item_w;
    }
    if cur_w > 1 {
        lines.push(Line::from(cur_spans));
    }
    if overflowed {
        if lines.len() >= max_lines {
            lines.truncate(max_lines.saturating_sub(1));
        }
        lines.push(Line::styled(
            " … More verified checks; enlarge terminal",
            Theme::dim(),
        ));
    }
    lines
}

fn finding_short_gain(finding: &Finding) -> &str {
    match &finding.est_gain {
        EstGain::Numeric { detail, .. } | EstGain::Clock { detail, .. } => detail.as_str(),
        EstGain::Qualitative { label, .. } => label.as_str(),
    }
}

fn render_findings_table<'a>(
    arena: &'a Bump,
    frame: &mut Frame,
    area: Rect,
    findings: &'a [Finding],
    pinned_first: bool,
    range: std::ops::Range<usize>,
    selected: usize,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let header = Row::new([
        Cell::from(Line::from(Span::styled("   SEV", Theme::dim()))),
        Cell::from(Line::from(Span::styled("SCOPE", Theme::dim()))),
        Cell::from(Line::from(Span::styled("FINDING", Theme::dim()))),
        Cell::from(
            Line::from(Span::styled("KEY METRIC", Theme::dim())).alignment(Alignment::Right),
        ),
        Cell::from(Line::from(Span::styled("EST. GAIN", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("CONF ", Theme::dim())).alignment(Alignment::Right)),
    ])
    .height(1);

    let mut rows = Vec::new();
    let make_row = |finding: &'a Finding, is_sel: bool| -> Row<'a> {
        let (level, sev_color) = severity(finding.severity);
        let marker = if is_sel { " > " } else { "   " };
        let primary = if finding.is_primary_anchor { ">> " } else { "" };
        let conf = match finding.confidence {
            Confidence::High => "High ",
            Confidence::Med => "Med ",
            Confidence::Low => "Low ",
        };
        let row_style = if is_sel {
            Theme::selected()
        } else if finding.is_primary_anchor {
            Theme::row_hi()
        } else {
            Theme::bg()
        };
        Row::new([
            Cell::from(Line::from(vec![
                Span::styled(marker, Theme::dim()),
                Span::styled(level, sev_color.add_modifier(Modifier::BOLD)),
            ])),
            Cell::from(Line::from(Span::styled(
                finding.scope.label(),
                scope_style(finding.scope),
            ))),
            Cell::from(Line::from(Span::styled(
                text!(arena, "{primary}{}", finding.title),
                if is_sel || finding.is_primary_anchor {
                    Theme::bright()
                } else {
                    Theme::fg_style()
                },
            ))),
            Cell::from(
                Line::from(Span::styled(finding.key_metric.as_str(), Theme::fg_style()))
                    .alignment(Alignment::Right),
            ),
            Cell::from(
                Line::from(Span::styled(finding_short_gain(finding), Theme::green()))
                    .alignment(Alignment::Right),
            ),
            Cell::from(Line::from(Span::styled(conf, Theme::dim())).alignment(Alignment::Right)),
        ])
        .style(row_style)
    };

    if pinned_first && !findings.is_empty() {
        rows.push(make_row(&findings[0], false));
    }
    let start = range.start;
    for (idx, finding) in findings[range].iter().enumerate() {
        rows.push(make_row(finding, idx + start == selected));
    }

    let table = Table::new(
        rows,
        [
            Constraint::Percentage(7),
            Constraint::Percentage(14),
            Constraint::Percentage(34),
            Constraint::Percentage(20),
            Constraint::Percentage(17),
            Constraint::Percentage(8),
        ],
    )
    .header(header)
    .column_spacing(1)
    .style(Theme::bg());
    frame.render_widget(table, area);
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_inner(arena, frame, area, app));
}

fn render_inner(arena: &Bump, frame: &mut Frame, mut area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let report = &app.snapshot.advisor;
    let available = report_available(report);
    let (verdict, proof) = if available {
        (report.verdict_label.as_str(), report.proof.as_str())
    } else if !report.evidence_gate_passed && !report.evidence_gate_reason.is_empty() {
        (
            "Insufficient Data",
            if report.proof.is_empty() {
                report.evidence_gate_reason.as_str()
            } else {
                report.proof.as_str()
            },
        )
    } else {
        (
            "Collecting baseline evidence...",
            text!(
                arena,
                "Evidence gate requires at least {} samples and active load.",
                app.config.advisor.min_samples.max(10)
            ),
        )
    };

    let plan_label = format_plan_top_bar_label(app.pack_plan.as_ref(), app.no_pmu);
    let mut header_spans = vec![
        Span::styled(" PRIMARY VERDICT: ", Theme::dim()),
        Span::styled(verdict, verdict_style(report, available)),
    ];
    if area.width >= 60 {
        header_spans.push(Span::styled("  │  ", Theme::muted()));
        header_spans.push(Span::styled(
            text!(
                arena,
                "{} samples │ {plan_label}",
                app.snapshot.pmu_sample_count
            ),
            Theme::dim(),
        ));
    }
    draw_lines(
        frame,
        take_rows(&mut area, 1),
        vec![Line::from(header_spans)],
    );
    let proof_lines = wrap_line(arena, labelled(" Proof: ", proof), area.width);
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
        arena,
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

    let max_healthy = if area.height >= 20 {
        6usize
    } else if area.height >= 12 {
        4usize
    } else if area.height >= 3 || report.findings.is_empty() {
        2usize
    } else {
        0usize
    };
    let healthy_lines = if max_healthy > 0 {
        healthy_panel_lines(arena, report, area.width, max_healthy)
    } else {
        Vec::new()
    };
    let healthy_rows = (healthy_lines.len() as u16).min((area.height / 3).max(1));
    let healthy_rule_h: u16 = u16::from(healthy_rows > 0 && area.height >= healthy_rows + 6);
    let finding_height = area.height.saturating_sub(healthy_rows + healthy_rule_h);
    if let Some(selected) = selection(app) {
        if finding_height > 0 {
            let details: Vec<_> = finding_details(arena, &report.findings[selected], proof)
                .into_iter()
                .flat_map(|line| wrap_line(arena, line, area.width))
                .collect();
            let detail_rows = details.len();
            let show_header = finding_height >= 8 && area.width >= 50;
            let header_h: u16 = u16::from(show_header);
            let usable_height = finding_height.saturating_sub(header_h);
            // Always retain one visible finding row, and reserve the rest for its explanation.
            let list_rows = usable_height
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

            if show_header && area.width >= 100 {
                let table_area = take_rows(&mut area, list_rows + 1);
                render_findings_table(
                    arena,
                    frame,
                    table_area,
                    &report.findings,
                    pinned,
                    start..start + list_len,
                    selected,
                );
            } else {
                if show_header {
                    draw_lines(
                        frame,
                        take_rows(&mut area, 1),
                        vec![Line::styled(
                            "   SEV  SCOPE         FINDING & METRIC",
                            Theme::dim(),
                        )],
                    );
                }
                let mut rows = Vec::new();
                if pinned {
                    rows.push(finding_row(arena, &report.findings[0], proof, false));
                }
                rows.extend(
                    report.findings[start..start + list_len]
                        .iter()
                        .enumerate()
                        .map(|(idx, finding)| {
                            finding_row(arena, finding, proof, idx + start == selected)
                        }),
                );
                draw_lines(frame, take_rows(&mut area, list_rows), rows);
            }

            let mut detail_height = usable_height - list_rows;
            if detail_height >= 7 {
                render_h_rule(frame, take_rows(&mut area, 1));
                detail_height -= 1;
            }
            let details = fit_rows(
                arena,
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
        let bottom_y = area.y + area.height.saturating_sub(healthy_rows);
        if healthy_rule_h > 0 && bottom_y > area.y {
            render_h_rule(frame, Rect::new(area.x, bottom_y - 1, area.width, 1));
        }
        let bottom = Rect::new(area.x, bottom_y, area.width, healthy_rows.min(area.height));
        let vis: Vec<_> = healthy_lines
            .into_iter()
            .take(usize::from(bottom.height))
            .collect();
        frame.render_widget(Paragraph::new(vis).style(Theme::bg()), bottom);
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
            interval_ms: 1000,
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
                    jump_tab: if idx == 8 { 8 } else { 4 },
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
            "Enter → 4 TLB",
            "Est. Gain: Tail latency — No numeric IPC estimate",
            "Why: Measured page walks",
            "Action: Inspect page backing",
            "Cascade: Fewer translation stalls",
            "Verified Healthy (1) cleared:",
            "✓ Branches (0.4 MPKI)",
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
        assert!(text.contains("Enter → 4 TLB"));
        assert!(text.contains("More finding details"), "{text}");
        assert!(text.contains("Verified Healthy (20)"), "{text}");
        assert!(text.contains("More verified checks"), "{text}");
    }

    #[test]
    fn linked_advisor_tab_preserves_selection() {
        let mut app = app();
        app.selected_row = 2;
        app.snapshot.advisor.findings[2].jump_tab = 6;
        assert!(render_text(&app, 100, 24).contains("Linked tab: 6 Advisor (current)"));
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.active_tab, Tab::Advisor);
        assert_eq!(app.selected_row, 2);
    }
}
