//! Tab 4: observed OS page sizes and read-only allocator evidence.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{layout::Rect, text::Line, widgets::Paragraph, Frame};
use zen2top_platform::allocator::{
    tier0::{Tier0Block, Tier0Metrics, Tier0Status},
    LiveInspectionStatus,
};

use super::{
    app::{App, WorkerCommand},
    chrome::Theme,
};

const MIB: u64 = 1024 * 1024;
const BLOCK_BYTES: u64 = 32 * MIB;

// Count logical rows without allocating strings for off-screen arena blocks.
struct Rows {
    offset: usize,
    limit: usize,
    total: usize,
    visible: Vec<Line<'static>>,
}

impl Rows {
    fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit,
            total: 0,
            visible: Vec::new(),
        }
    }

    fn push(&mut self, line: impl FnOnce() -> Line<'static>) {
        if self.total >= self.offset && self.visible.len() < self.limit {
            self.visible.push(line());
        }
        self.total += 1;
    }

    fn heading(&mut self, label: &'static str) {
        self.push(|| Line::styled(label, Theme::bright()));
    }

    fn note(&mut self, label: &'static str) {
        self.push(|| Line::styled(label, Theme::dim()));
    }
}

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    let delta = match key.code {
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::PageDown => 8,
        KeyCode::PageUp => -8,
        KeyCode::Home => {
            app.selected_row = 0;
            return true;
        }
        _ => return false,
    };
    let last = memory_rows(app, 0, 0).total.saturating_sub(1);
    app.selected_row = app
        .selected_row
        .min(last)
        .saturating_add_signed(delta)
        .min(last);
    true
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    // Both page-size columns and a complete 32-block arena row need this
    // width. A clipped decimal or bitmap can misrepresent the observation.
    if area.width < 39 {
        frame.render_widget(
            Paragraph::new("Widen to 39 cols for memory data.").style(Theme::bg()),
            area,
        );
        return;
    }
    let limit = usize::from(area.height);
    let mut rows = memory_rows(app, app.selected_row, limit);
    // The latest observation may contain fewer arenas than the previous one.
    if app.selected_row >= rows.total {
        rows = memory_rows(app, rows.total.saturating_sub(limit), limit);
    }
    frame.render_widget(Paragraph::new(rows.visible).style(Theme::bg()), area);
}

fn memory_rows(app: &App, offset: usize, limit: usize) -> Rows {
    let mut rows = Rows::new(offset, limit);
    let os = &app.snapshot.win32_etw;
    let available = |name: &str| os.available_metrics.iter().any(|metric| metric == name);
    let measured = |name: &str, value: f64, unit: &str| {
        if available(name) && value.is_finite() && value >= 0.0 {
            format!("{value:.1}{unit}")
        } else {
            "unavailable".into()
        }
    };
    rows.heading(" Memory & Allocator  (↑↓ / j/k scroll)");
    rows.push(|| {
        Line::from(format!(
            " RAM free: {} │ Commit: {}",
            measured("free_ram_pct", os.free_ram_pct, "%"),
            measured("commit_pct", os.commit_pct, "%"),
        ))
    });
    rows.push(|| {
        Line::from(format!(
            " Hard faults: {}",
            measured(
                "hard_page_faults_per_sec",
                os.hard_page_faults_per_sec,
                "/s"
            )
        ))
    });
    rows.heading(" ── Layer 1 · OS VA map ──");
    if !app.target.is_attached() {
        rows.note(" Attach a target (p) for memory inspection.");
        return rows;
    }

    // LiveWin32Sampler publishes jit_exec_4k_mib availability only when the
    // VA scan completes without failed page queries or budget exhaustion.
    // A default/partial breakdown has no separate availability marker.
    let va = &os.va_map;
    let breakdown = [
        ("Private RW", va.private_rw_2m_mib, va.private_rw_4k_mib),
        ("JIT", va.jit_2m_mib, va.jit_4k_mib),
        ("Mapped", va.mapped_2m_mib, va.mapped_4k_mib),
        ("Image", va.image_2m_mib, va.image_4k_mib),
    ];
    if available("jit_exec_4k_mib")
        && breakdown.iter().all(|(_, large, small)| {
            large.is_finite() && *large >= 0.0 && small.is_finite() && *small >= 0.0
        })
    {
        rows.push(|| {
            Line::styled(
                format!(" {:<10} {:>12} {:>12}", "MiB", "2 MiB pages", "4 KiB pages"),
                Theme::dim(),
            )
        });
        for (label, large, small) in breakdown {
            rows.push(|| Line::from(format!(" {label:<10} {large:>12.3} {small:>12.3}")));
        }
        rows.note(" Observed resident VA bytes only; unknown sizes excluded.");
        rows.note(" JIT = private executable; not proof of generated code.");
    } else {
        rows.note(" VA map unavailable or incomplete in this snapshot.");
    }

    rows.heading(" ── Layer 2 · Allocator (read-only) ──");
    let Some(report) = &app.snapshot.allocator_report else {
        rows.note(" Allocator observation unavailable.");
        return rows;
    };
    rows.push(|| Line::from(format!(" Allocator: {}", report.kind.generic_label())));
    if !report.detection_method.is_empty() {
        rows.push(|| Line::from(format!(" Detection: {}", report.detection_method)));
    }
    if let Some(module) = &report.matched_module {
        rows.push(|| Line::from(format!(" Module: {module}")));
    }
    let Some(live) = &report.live else {
        rows.note(" Layer 1 classification only; no live allocator inspection.");
        return rows;
    };
    let status = match live.status {
        LiveInspectionStatus::Complete => "complete",
        LiveInspectionStatus::Partial => "partial",
        LiveInspectionStatus::AccessDenied => "access denied",
        LiveInspectionStatus::TargetUnavailable => "target unavailable",
        LiveInspectionStatus::Unavailable => "unavailable",
    };
    rows.push(|| Line::from(format!(" Live observation: {status}")));
    if let Some(reason) = &live.reason {
        rows.push(|| Line::styled(format!(" {reason}"), Theme::dim()));
    }
    if !matches!(
        live.status,
        LiveInspectionStatus::Complete | LiveInspectionStatus::Partial
    ) {
        return rows;
    }

    let Some(tier0) = &live.tier0 else {
        rows.note(" Tier0 internal metrics unavailable.");
        return rows;
    };
    let status = match tier0.status {
        Tier0Status::Available if tier0.verified_build => "exact build",
        Tier0Status::Available => "unverified build",
        Tier0Status::UnsupportedBuild => "unsupported build",
        Tier0Status::AccessDenied => "access denied",
        Tier0Status::Unavailable => "unavailable",
    };
    rows.push(|| Line::from(format!(" Tier0: {status}")));
    if !tier0.reason.is_empty() {
        rows.push(|| Line::styled(format!(" {}", tier0.reason), Theme::dim()));
    }
    if tier0.status != Tier0Status::Available || !tier0.verified_build {
        return rows;
    }
    let Some(metrics) = &tier0.metrics else {
        rows.note(" No arena or global statistics snapshot.");
        return rows;
    };
    if metrics.arena_block_bytes != BLOCK_BYTES {
        rows.note(" Unsupported allocator block size; heatmap unavailable.");
    } else {
        arena_rows(&mut rows, metrics);
    }
    stats_rows(&mut rows, metrics);
    rows
}

fn block_glyph(block: &Tier0Block) -> char {
    if block.in_use {
        '█'
    } else {
        match block.potentially_dirty {
            Some(true) => '▓',
            Some(false) => '░',
            None => '?',
        }
    }
}

fn arena_rows(rows: &mut Rows, metrics: &Tier0Metrics) {
    rows.heading(" Arena heatmap · 32 MiB/block, 1 GiB/row");
    rows.note(" █ in use  ▓ free, possibly dirty  ░ free, not marked dirty");
    rows.note(" ? free, dirtiness unknown; no historical peak bitmap.");
    rows.note(" Allocator flags do not prove physical page size.");
    if metrics.arenas.is_empty() {
        rows.note(" No arenas observed.");
    }
    for arena in &metrics.arenas {
        rows.push(|| {
            Line::from(format!(
                " Arena {} @ 0x{:X} │ reserved {} MiB",
                arena.id,
                arena.start,
                arena.reserved_bytes / MIB
            ))
        });
        rows.push(|| {
            Line::styled(
                format!(
                    " Large flag: {} │ Pinned: {} │ NUMA: {}",
                    arena.allocator_large, arena.pinned, arena.numa_node
                ),
                Theme::dim(),
            )
        });
        for (chunk, blocks) in arena.chunks.iter().enumerate() {
            rows.push(|| {
                let glyphs: String = blocks.iter().map(block_glyph).collect();
                Line::from(format!(" {chunk:>4} {glyphs}"))
            });
        }
    }
}

fn stats_rows(rows: &mut Rows, metrics: &Tier0Metrics) {
    let stats = &metrics.global_stats;
    rows.heading(" Global statistics · raw allocator counters");
    rows.note(" May be disabled or unmerged; not process-wide totals.");
    rows.push(|| Line::styled(format!(" {}", stats.collection_note), Theme::dim()));
    for (name, count) in &stats.counts {
        rows.push(|| {
            let freed = count
                .freed
                .map_or_else(String::new, |value| format!(" freed={value}"));
            Line::from(format!(
                " {name}: cur={} peak={} total={}{freed}",
                count.current, count.peak, count.total
            ))
        });
    }
    for (name, counter) in &stats.counters {
        rows.push(|| {
            let count = counter
                .count
                .map_or_else(String::new, |value| format!(" count={value}"));
            Line::from(format!(" {name}: total={}{count}", counter.total))
        });
    }
    for (label, bins) in [
        ("Malloc bin", &stats.malloc_bins),
        ("Page bin", &stats.page_bins),
    ] {
        for (index, count) in bins.iter().enumerate() {
            rows.push(|| {
                let freed = count
                    .freed
                    .map_or_else(String::new, |value| format!(" freed={value}"));
                Line::from(format!(
                    " {label} {index}: cur={} peak={} total={}{freed}",
                    count.current, count.peak, count.total
                ))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::{
        allocator::{
            tier0::{
                Tier0Arena, Tier0GlobalStats, Tier0Inspection, Tier0Layout, Tier0StatCount,
                Tier0StatCounter,
            },
            AllocatorKind, AllocatorReport, LiveInspection,
        },
        core::config::Zen2Config,
        headless::VaMapBreakdown,
    };

    fn app() -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: Vec::new(),
            no_pmu: true,
            interval_sec: 1,
            target: TargetState::Attached {
                pid: 7,
                name: "fixture".into(),
            },
            logical_cpus: None,
            active_baseline: None,
        })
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
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn report() -> AllocatorReport {
        let block = |in_use, potentially_dirty| Tier0Block {
            in_use,
            potentially_dirty,
            committed: None,
            abandoned: false,
            purge_pending: None,
        };
        AllocatorReport {
            kind: AllocatorKind::Mimalloc,
            detection_method: "Verified fixture".into(),
            live: Some(LiveInspection {
                status: LiveInspectionStatus::Partial,
                reason: Some("Other module inspection incomplete".into()),
                tier0: Some(Tier0Inspection {
                    status: Tier0Status::Available,
                    verified_build: true,
                    reason: "Exact build; best-effort snapshot".into(),
                    metrics: Some(Tier0Metrics {
                        layout: Tier0Layout::V219Release,
                        arena_block_bytes: BLOCK_BYTES,
                        arenas: vec![Tier0Arena {
                            id: 2,
                            start: 0x10000000,
                            reserved_bytes: 36 * BLOCK_BYTES,
                            allocator_large: true,
                            pinned: false,
                            numa_node: 0,
                            chunks: vec![
                                vec![block(false, Some(false)); 32],
                                vec![
                                    block(true, None),
                                    block(false, Some(true)),
                                    block(false, Some(false)),
                                    block(false, None),
                                ],
                            ],
                        }],
                        global_stats: Tier0GlobalStats {
                            format_version: None,
                            collection_note: "Fixture raw counters; may be unmerged".into(),
                            counts: [(
                                "reserved".into(),
                                Tier0StatCount {
                                    total: 123,
                                    freed: Some(23),
                                    peak: 100,
                                    current: -1,
                                },
                            )]
                            .into(),
                            counters: [(
                                "arena_count".into(),
                                Tier0StatCounter {
                                    total: 2,
                                    count: None,
                                },
                            )]
                            .into(),
                            malloc_bins: Vec::new(),
                            page_bins: Vec::new(),
                        },
                    }),
                }),
            }),
            ..AllocatorReport::default()
        }
    }

    #[test]
    fn complete_va_map_renders_all_four_buckets_and_observed_zero() {
        let mut app = app();
        app.snapshot.win32_etw.available_metrics = vec!["jit_exec_4k_mib".into()];
        app.snapshot.win32_etw.va_map = VaMapBreakdown {
            private_rw_2m_mib: 8.0,
            private_rw_4k_mib: 1.0 / 256.0,
            jit_2m_mib: 0.0,
            jit_4k_mib: 3.0,
            mapped_2m_mib: 4.0,
            mapped_4k_mib: 5.0,
            image_2m_mib: 6.0,
            image_4k_mib: 7.0,
        };
        let rendered = render_text(&app, 100, 24);
        assert!(rendered.contains("2 MiB pages"));
        assert!(rendered.contains("4 KiB pages"));
        for expected in [
            "Private RW 8.000 0.004",
            "JIT 0.000 3.000",
            "Mapped 4.000 5.000",
            "Image 6.000 7.000",
        ] {
            assert!(rendered
                .lines()
                .any(|line| { line.split_whitespace().collect::<Vec<_>>().join(" ") == expected }));
        }
        assert!(rendered.contains("unknown sizes excluded"));
        assert!(rendered.contains("RAM free: unavailable"));
        assert!(rendered.contains("Hard faults: unavailable"));
    }

    #[test]
    fn incomplete_or_detached_va_map_never_presents_unavailable_zeros() {
        let mut app = app();
        app.snapshot.win32_etw.va_map.private_rw_2m_mib = 99.0;
        app.snapshot.allocator_report = Some(report());
        let incomplete = render_text(&app, 100, 40);
        assert!(incomplete.contains("VA map unavailable or incomplete"));
        assert!(!incomplete.contains("99.000"));
        assert!(!incomplete.contains("0.000"));
        app.snapshot.win32_etw.available_metrics = vec!["jit_exec_4k_mib".into()];
        app.target = TargetState::SystemWide;
        let detached = render_text(&app, 100, 40);
        assert!(detached.contains("Attach a target"));
        assert!(!detached.contains("99.000"));
        assert!(!detached.contains("Arena 2"));
    }

    #[test]
    fn verified_arena_heatmap_preserves_block_states_and_raw_stats() {
        let mut app = app();
        app.snapshot.allocator_report = Some(report());
        let rendered = render_text(&app, 110, 40);
        assert!(rendered.contains("Live observation: partial"));
        assert!(rendered.contains("Other module inspection incomplete"));
        assert!(rendered.contains("Tier0: exact build"));
        assert!(rendered.contains("32 MiB/block, 1 GiB/row"));
        assert!(rendered.contains("Arena 2 @ 0x10000000 │ reserved 1152 MiB"));
        assert!(rendered.contains("0 ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░"));
        assert!(rendered.lines().any(|line| line.trim() == "1 █▓░?"));
        assert!(rendered.contains("Allocator flags do not prove physical page size"));
        assert!(rendered.contains("no historical peak bitmap"));
        assert!(rendered.contains("reserved: cur=-1 peak=100 total=123 freed=23"));
        assert!(rendered.contains("arena_count: total=2"));
        assert!(rendered.contains("May be disabled or unmerged"));
    }

    #[test]
    fn unsupported_or_denied_build_never_displays_arena_data() {
        let mut app = app();
        let mut report = report();
        let tier0 = report.live.as_mut().unwrap().tier0.as_mut().unwrap();
        tier0.status = Tier0Status::UnsupportedBuild;
        tier0.verified_build = false;
        tier0.reason = "no exact Tier0 build profile".into();
        // Even an inconsistent report must never present unverified metrics.
        app.snapshot.allocator_report = Some(report);
        let unsupported = render_text(&app, 100, 40);
        assert!(unsupported.contains("Tier0: unsupported build"));
        assert!(unsupported.contains("no exact Tier0 build profile"));
        assert!(!unsupported.contains("Arena 2"));
        let tier0 = app
            .snapshot
            .allocator_report
            .as_mut()
            .unwrap()
            .live
            .as_mut()
            .unwrap()
            .tier0
            .as_mut()
            .unwrap();
        tier0.status = Tier0Status::Available;
        let unverified = render_text(&app, 100, 40);
        assert!(unverified.contains("Tier0: unverified build"));
        assert!(!unverified.contains("Arena 2"));
        let live = app
            .snapshot
            .allocator_report
            .as_mut()
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        live.status = LiveInspectionStatus::AccessDenied;
        live.reason = Some("Read access denied".into());
        let denied = render_text(&app, 100, 40);
        assert!(denied.contains("Live observation: access denied"));
        assert!(denied.contains("Read access denied"));
        assert!(!denied.contains("Arena 2"));
    }

    #[test]
    fn small_viewport_can_scroll_to_heatmap_and_clamps_stale_selection() {
        let mut app = app();
        app.snapshot.allocator_report = Some(report());
        for _ in 0..2 {
            assert!(handle_key(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                &mut Vec::new()
            ));
        }
        let rendered = render_text(&app, 45, 5);
        assert!(rendered.contains("Arena 2"));
        assert!(rendered.contains("0 ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░"));
        assert!(render_text(&app, 30, 5).contains("Widen to 39 cols"));
        let _ = render_text(&app, 1, 1);
        app.snapshot.allocator_report = None;
        assert!(render_text(&app, 50, 5).contains("Allocator observation unavailable"));
    }
}
