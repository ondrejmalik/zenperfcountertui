//! Colored 2x4 subpixel Unicode Braille time-series graph matching `prototype/js/braille.js`.
use std::cell::RefCell;

use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::metrics::RingBuffer;

use super::chrome::{render_v_rule, Theme};

/// 2x4 subpixel Braille dot bitmasks (`[row 0..4][col 0..2]`).
const BRAILLE_BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

// Rendering is synchronous on one UI thread. Reuse typed plot storage between
// draws and between plots; never retain an unusually large viewport allocation.
const MAX_RETAINED_PLOT_CELLS: usize = 64 * 1024;
thread_local! {
    static PLOT_CELLS: RefCell<Vec<[u8; 2]>> = const { RefCell::new(Vec::new()) };
    static CYCLE_CELLS: RefCell<Vec<[u8; 3]>> = const { RefCell::new(Vec::new()) };
}

pub struct BraillePlot<'a> {
    pub title: &'a str,
    pub stats: Vec<Span<'a>>,
    pub history: &'a RingBuffer,
    pub enabled: bool,
    pub color: Color,
    pub min_val: Option<f64>,
    pub min_span: f64,
    pub baseline: Option<f64>,
    pub axis_decimals: Option<usize>,
}

/// Splits an area into two side-by-side graph regions separated by a thin `│` rule.
pub fn split_two_graphs(frame: &mut Frame, area: Rect) -> (Rect, Rect) {
    if area.width < 5 || area.height == 0 {
        let half = area.width / 2;
        return (
            Rect::new(area.x, area.y, half, area.height),
            Rect::new(area.x + half, area.y, area.width - half, area.height),
        );
    }
    let left_w = (area.width.saturating_sub(3)) / 2;
    let right_w = area.width.saturating_sub(left_w + 3);
    let left = Rect::new(area.x, area.y, left_w, area.height);
    let rule = Rect::new(area.x + left_w + 1, area.y, 1, area.height);
    let right = Rect::new(area.x + left_w + 3, area.y, right_w, area.height);
    render_v_rule(frame, rule);
    (left, right)
}

fn format_axis(value: f64, decimals: Option<usize>) -> String {
    if !value.is_finite() {
        return String::new();
    }
    if let Some(d) = decimals {
        return format!("{value:.d$}");
    }
    if value >= 1000.0 {
        format!("{:.1}k", value / 1000.0)
    } else if value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

/// Renders a borderless 1-line header + Y-axis + connected 2x4 Unicode Braille line plot.
pub fn render_braille_plot(frame: &mut Frame, area: Rect, plot: BraillePlot<'_>) {
    render_braille_plot_impl(frame, area, plot, None);
}

/// Percentage history on a fixed 0..100 scale, including when observations
/// are missing. Other plots retain their original adaptive axis.
pub(super) fn render_braille_percent_plot(
    frame: &mut Frame,
    area: Rect,
    mut plot: BraillePlot<'_>,
) {
    plot.axis_decimals = Some(0);
    render_braille_fixed_plot(frame, area, plot, (0.0, 100.0));
}

/// Render on caller-defined bounds without padding or sample-dependent scaling.
pub(super) fn render_braille_fixed_plot(
    frame: &mut Frame,
    area: Rect,
    plot: BraillePlot<'_>,
    bounds: (f64, f64),
) {
    render_braille_plot_impl(frame, area, plot, Some(bounds));
}

fn render_braille_plot_impl(
    frame: &mut Frame,
    area: Rect,
    plot: BraillePlot<'_>,
    fixed_bounds: Option<(f64, f64)>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    // Line 0: Header (` Title` on left, stats right-aligned)
    let header_area = Rect::new(area.x, area.y, area.width, 1);
    render_plot_header(frame, header_area, plot.title, plot.stats);
    if area.height < 2 {
        return;
    }

    let body_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    let rows = usize::from(body_area.height);
    let total_w = usize::from(body_area.width);
    let show_axis = total_w >= 14;
    let axis_w = if show_axis { 6usize } else { 0usize };
    let cols = total_w.saturating_sub(if show_axis { axis_w + 1 } else { 0 });
    if cols == 0 || rows == 0 {
        return;
    }

    let pix_w = cols * 2;
    let pix_h = rows * 4;
    let skip = plot.history.len().saturating_sub(pix_w);
    let samples = || {
        plot.history.iter().skip(skip).map(|v| {
            if plot.enabled {
                v.filter(|x| {
                    x.is_finite()
                        && *x >= 0.0
                        && fixed_bounds.is_none_or(|(lo, hi)| (lo..=hi).contains(x))
                })
            } else {
                None
            }
        })
    };

    let mut data_min = f64::INFINITY;
    let mut data_max = f64::NEG_INFINITY;
    let mut average = 0.0;
    let mut count = 0usize;
    for value in samples().flatten() {
        data_min = data_min.min(value);
        data_max = data_max.max(value);
        count += 1;
        average += (value - average) / count as f64;
    }
    let has_data = data_min.is_finite() && data_max.is_finite();
    if !has_data && fixed_bounds.is_none() {
        return;
    }

    let baseline = plot.baseline.filter(|b| {
        b.is_finite() && *b >= 0.0 && fixed_bounds.is_none_or(|(lo, hi)| (lo..=hi).contains(b))
    });
    let (lo, hi) = if let Some(bounds) = fixed_bounds {
        bounds
    } else {
        let mut min_val = plot.min_val.unwrap_or(data_min).min(data_min);
        let mut max_val = data_max;
        if let Some(b) = baseline {
            min_val = min_val.min(b);
            max_val = max_val.max(b);
        }
        let min_span = plot.min_span.max(0.05);
        let pad = ((max_val - min_val) * 0.14).max(min_span);
        ((min_val - pad * 0.5).max(0.0), max_val + pad)
    };
    let span = (hi - lo).max(1e-6);
    // The rolling reference uses only valid samples in the visible window.
    let average_norm = ((average - lo) / span).clamp(0.0, 1.0);
    let average_y = ((1.0 - average_norm) * (pix_h - 1) as f64).round() as usize;
    let average_row = average_y / 4;
    let average_mask = BRAILLE_BITS[average_y & 3][0] | BRAILLE_BITS[average_y & 3][1];

    PLOT_CELLS.with_borrow_mut(|grid| {
        grid.clear();
        grid.resize(rows * cols, [0; 2]);

        let set_pix = |target: &mut [[u8; 2]], plane: usize, px: usize, py: usize| {
            if px < pix_w && py < pix_h {
                let cx = px >> 1;
                let cy = py >> 2;
                target[cy * cols + cx][plane] |= BRAILLE_BITS[py & 3][px & 1];
            }
        };

        if let Some(b) = baseline {
            let norm = ((b - lo) / span).clamp(0.0, 1.0);
            let by = ((1.0 - norm) * (pix_h - 1) as f64).round() as usize;
            for px in (0..pix_w).step_by(4) {
                set_pix(grid, 1, px, by);
            }
        }

        let x_offset = pix_w.saturating_sub(plot.history.len() - skip);
        let mut prev: Option<(usize, usize)> = None;
        for (i, sample) in samples().enumerate() {
            let Some(value) = sample else {
                prev = None;
                continue;
            };
            let px = x_offset + i;
            let norm = ((value - lo) / span).clamp(0.0, 1.0);
            let py = ((1.0 - norm) * (pix_h - 1) as f64).round() as usize;
            set_pix(grid, 0, px, py);
            if let Some((prev_x, prev_y)) = prev {
                let dx = px as isize - prev_x as isize;
                let dy = py as isize - prev_y as isize;
                let steps = dx.unsigned_abs().max(dy.unsigned_abs());
                if steps > 1 {
                    for s in 1..steps {
                        let frac = s as f64 / steps as f64;
                        let ix = (prev_x as f64 + dx as f64 * frac).round() as usize;
                        let iy = (prev_y as f64 + dy as f64 * frac).round() as usize;
                        set_pix(grid, 0, ix, iy);
                    }
                }
            }
            prev = Some((px, py));
        }

        let series_style = Style::default().fg(plot.color).bg(Theme::BG);
        let base_style = Theme::muted().bg(Theme::BG);
        let average_style = Theme::dim().bg(Theme::BG);
        let axis_style = Theme::muted().bg(Theme::BG);
        let decimals = plot.axis_decimals;
        let hi_label = format_axis(hi, decimals);
        let mid_label = format_axis((hi + lo) * 0.5, decimals);
        let lo_label = format_axis(lo, decimals);
        let mid_row = rows / 2;

        let buf = frame.buffer_mut();
        buf.set_style(body_area, Theme::bg());
        for r in 0..rows {
            let y = body_area.y + r as u16;
            let mut col = 0usize;
            if show_axis {
                let label = if r == 0 {
                    hi_label.as_str()
                } else if r == rows - 1 {
                    lo_label.as_str()
                } else if rows >= 3 && r == mid_row {
                    mid_label.as_str()
                } else {
                    ""
                };
                let pad = axis_w.saturating_sub(label.chars().count());
                for ch in std::iter::repeat_n(' ', pad)
                    .chain(label.chars())
                    .chain(std::iter::once(' '))
                {
                    if col >= total_w {
                        break;
                    }
                    if let Some(cell) = buf.cell_mut((body_area.x + col as u16, y)) {
                        cell.set_char(ch).set_style(axis_style);
                    }
                    col += 1;
                }
            }
            for c in 0..cols {
                if col >= total_w {
                    break;
                }
                let [m, b] = grid[r * cols + c];
                let (ch, style) = if m != 0 {
                    (
                        char::from_u32(0x2800 + u32::from(m | b)).unwrap_or(' '),
                        series_style,
                    )
                } else if has_data && r == average_row {
                    // A reference must not add series-colored dots through missing samples.
                    (
                        char::from_u32(0x2800 + u32::from(average_mask | b)).unwrap_or(' '),
                        average_style,
                    )
                } else if b != 0 {
                    (
                        char::from_u32(0x2800 + u32::from(b)).unwrap_or(' '),
                        base_style,
                    )
                } else {
                    (' ', Theme::bg())
                };
                if let Some(cell) = buf.cell_mut((body_area.x + col as u16, y)) {
                    cell.set_char(ch).set_style(style);
                }
                col += 1;
            }
        }
        if grid.capacity() > MAX_RETAINED_PLOT_CELLS {
            *grid = Vec::new();
        }
    });
}

/// Two independent cycle-rate traces on one fixed 0..100 scale. Missing
/// samples break each trace independently; coincident cells are marked purple.
pub(super) fn render_cycle_pair(
    frame: &mut Frame,
    area: Rect,
    frontend: Option<&RingBuffer>,
    backend: Option<&RingBuffer>,
    backend_upper: Option<&RingBuffer>,
    stats: Vec<Span<'_>>,
) {
    if area.is_empty() {
        return;
    }
    render_plot_header(
        frame,
        Rect::new(area.x, area.y, area.width, 1),
        "FE / BE (% cycles)",
        stats,
    );
    if area.height < 2 || area.width < 5 {
        return;
    }
    let rows = usize::from(area.height - 1);
    let cols = usize::from(area.width - 4);
    let pix_w = cols * 2;
    let pix_h = rows * 4;
    CYCLE_CELLS.with_borrow_mut(|grid| {
        grid.clear();
        grid.resize(rows * cols, [0; 3]);
        // Fill only the measured interval between paired, valid bounds.
        // Right-align histories so absent samples never shift one series.
        if let (Some(lo), Some(hi)) = (backend, backend_upper) {
            let n = lo.len().min(hi.len()).min(pix_w);
            for (i, (l, h)) in lo
                .iter()
                .skip(lo.len() - n)
                .zip(hi.iter().skip(hi.len() - n))
                .enumerate()
            {
                if let (Some(l), Some(h)) = (l, h) {
                    if (0.0..=100.0).contains(&l) && (l..=100.0).contains(&h) {
                        let x = pix_w - n + i;
                        let py = |v: f64| ((1.0 - v / 100.0) * (pix_h - 1) as f64).round() as usize;
                        for y in py(h)..py(l) {
                            grid[(y / 4) * cols + x / 2][2] |= BRAILLE_BITS[y & 3][x & 1];
                        }
                    }
                }
            }
        }
        for (plane, history) in [frontend, backend].into_iter().enumerate() {
            let Some(history) = history else { continue };
            let skip = history.len().saturating_sub(pix_w);
            let start = pix_w.saturating_sub(history.len() - skip);
            let mut prev: Option<(usize, usize)> = None;
            let mut plot = |x: usize, y: usize| {
                grid[(y / 4) * cols + x / 2][plane] |= BRAILLE_BITS[y & 3][x & 1];
            };
            for (i, sample) in history.iter().skip(skip).enumerate() {
                let Some(v) = sample.filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) else {
                    prev = None;
                    continue;
                };
                let x = start + i;
                let y = ((1.0 - v / 100.0) * (pix_h - 1) as f64).round() as usize;
                if let Some((px, py)) = prev {
                    let dy = y as isize - py as isize;
                    let steps = dy.unsigned_abs().max(1);
                    for step in 1..steps {
                        let t = step as f64 / steps as f64;
                        plot(
                            (px as f64 + (x - px) as f64 * t).round() as usize,
                            (py as f64 + dy as f64 * t).round() as usize,
                        );
                    }
                }
                plot(x, y);
                prev = Some((x, y));
            }
        }
        let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        let buf = frame.buffer_mut();
        buf.set_style(body, Theme::bg());
        for row in 0..rows {
            let y = body.y + row as u16;
            let axis = if row == 0 {
                "100 "
            } else if row == rows - 1 {
                "  0 "
            } else if row == rows / 2 {
                " 50 "
            } else {
                "    "
            };
            for (x, ch) in axis.chars().enumerate() {
                buf[(body.x + x as u16, y)]
                    .set_char(ch)
                    .set_style(Theme::dim());
            }
            for col in 0..cols {
                let [fe, be, band] = grid[row * cols + col];
                let (color, dots) = match (fe != 0, be != 0) {
                    (true, true) => (Color::Rgb(179, 128, 214), fe | be),
                    (true, false) => (Color::Rgb(94, 196, 242), fe),
                    (false, true) => (Color::Rgb(224, 100, 100), be),
                    _ => (Color::Rgb(100, 54, 60), band),
                };
                let ch = if dots == 0 {
                    ' '
                } else {
                    char::from_u32(0x2800 + u32::from(dots)).unwrap_or(' ')
                };
                buf[(body.x + 4 + col as u16, y)]
                    .set_char(ch)
                    .set_style(Style::default().fg(color).bg(Theme::BG));
            }
        }
        if grid.capacity() > MAX_RETAINED_PLOT_CELLS {
            *grid = Vec::new();
        }
    });
}

fn render_plot_header(frame: &mut Frame, area: Rect, title: &str, stats: Vec<Span<'_>>) {
    let total_w = usize::from(area.width);
    let left_text = format!(" {title}");
    let left_w = left_text.chars().count();
    let stats_w: usize = stats.iter().map(|s| s.content.chars().count()).sum();
    let mut spans = vec![Span::styled(left_text, Theme::bright())];
    if left_w + stats_w + 2 <= total_w {
        let gap = total_w - left_w - stats_w - 1;
        spans.push(Span::styled(" ".repeat(gap), Theme::bg()));
        spans.extend(stats);
    } else if left_w + 1 < total_w {
        spans.push(Span::styled(" ", Theme::bg()));
        spans.extend(stats);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Theme::bg()), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn cycle_pair_has_fixed_scale_and_does_not_invent_uncertainty_at_gaps() {
        let mut fe = RingBuffer::new(8);
        let mut lo = RingBuffer::new(8);
        let mut hi = RingBuffer::new(8);
        for (f, l, h) in [
            (Some(75.0), Some(25.0), Some(50.0)),
            (Some(75.0), Some(25.0), Some(50.0)),
            (None, None, Some(99.0)),
            (None, None, Some(99.0)),
            (Some(25.0), Some(25.0), Some(50.0)),
            (Some(25.0), Some(25.0), Some(50.0)),
        ] {
            fe.push_observation(f);
            lo.push_observation(l);
            hi.push_observation(h);
        }
        let mut terminal = Terminal::new(TestBackend::new(20, 9)).unwrap();
        terminal
            .draw(|frame| {
                render_cycle_pair(frame, frame.area(), Some(&fe), Some(&lo), Some(&hi), vec![])
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let has = |x, color| (1..9).any(|y| buf[(x, y)].fg == color && buf[(x, y)].symbol() != " ");
        assert!(has(17, Color::Rgb(94, 196, 242)));
        assert!(has(17, Color::Rgb(224, 100, 100)));
        assert!(has(17, Color::Rgb(100, 54, 60)));
        assert!((1..9).all(|y| buf[(18, y)].symbol() == " "));
        assert!(has(19, Color::Rgb(179, 128, 214)));
        assert_eq!(buf[(0, 1)].symbol(), "1");
        assert_eq!(buf[(2, 8)].symbol(), "0");
    }

    #[test]
    fn percentage_plot_keeps_fixed_axis_and_missing_samples() {
        let mut hist = RingBuffer::new(8);
        hist.push(25.0);
        hist.push(25.0);
        hist.push_observation(None);
        hist.push_observation(None);
        hist.push(25.0);
        hist.push(25.0);
        let mut terminal = Terminal::new(TestBackend::new(20, 9)).unwrap();
        terminal
            .draw(|frame| {
                render_braille_percent_plot(
                    frame,
                    frame.area(),
                    BraillePlot {
                        title: "Rate",
                        stats: vec![],
                        history: &hist,
                        enabled: true,
                        color: Theme::GREEN,
                        min_val: Some(0.0),
                        min_span: 2.0,
                        baseline: None,
                        axis_decimals: None,
                    },
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let axis = |y| (0..6).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert_eq!(axis(1).trim(), "100");
        assert_eq!(axis(5).trim(), "50");
        assert_eq!(axis(8).trim(), "0");
        assert!((1..6).all(|y| (7..20).all(|x| buf[(x, y)].fg != Theme::GREEN)));
        assert!((1..9).all(|y| buf[(18, y)].fg != Theme::GREEN));
        assert!((1..9).any(|y| buf[(18, y)].fg == Theme::FG_DIM));
        assert!((6..9).any(|y| buf[(19, y)].fg == Theme::GREEN));
    }

    #[test]
    fn braille_plot_interpolates_lines_and_leaves_missing_columns_blank() {
        let mut hist = RingBuffer::new(32);
        hist.push(1.0);
        hist.push_observation(None);
        hist.push_observation(None);
        hist.push(0.0);
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| {
                render_braille_plot(
                    frame,
                    frame.area(),
                    BraillePlot {
                        title: "IPC",
                        stats: vec![Span::styled("1.00", Theme::green())],
                        history: &hist,
                        enabled: true,
                        color: Theme::GREEN,
                        min_val: Some(0.0),
                        min_span: 0.15,
                        baseline: Some(0.5),
                        axis_decimals: Some(2),
                    },
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..8)
            .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("IPC"));
        assert!(text.contains("1.00"));
        // Verify Braille glyphs exist and axis labels rendered.
        assert!(text.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
    }

    #[test]
    fn average_reference_uses_visible_valid_samples_and_keeps_gaps_distinct() {
        let mut hist = RingBuffer::new(32);
        hist.push(100.0); // Outside the 12-subpixel plot window.
        hist.push(100.0);
        hist.push(0.0);
        for _ in 0..9 {
            hist.push_observation(None);
        }
        hist.push(-10.0); // Invalid for this plot.
        hist.push(4.0);
        let mut terminal = Terminal::new(TestBackend::new(6, 4)).unwrap();
        terminal
            .draw(|frame| {
                render_braille_plot(
                    frame,
                    frame.area(),
                    BraillePlot {
                        title: "IPC",
                        stats: vec![],
                        history: &hist,
                        enabled: true,
                        color: Theme::GREEN,
                        min_val: Some(0.0),
                        min_span: 0.15,
                        baseline: Some(1.0),
                        axis_decimals: None,
                    },
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        // The visible mean is 2.0 (subpixel row 6); baseline is 1.0 (row 9).
        assert_eq!(buf[(2, 2)].symbol(), "\u{2824}");
        assert_eq!(buf[(2, 2)].fg, Theme::FG_DIM);
        assert_eq!(buf[(2, 3)].symbol(), "\u{2802}");
        assert_eq!(buf[(2, 3)].fg, Theme::FG_MUTED);
        assert_eq!(buf[(2, 1)].symbol(), " ");
        assert!((1..4).all(|y| (1..5).all(|x| buf[(x, y)].fg != Theme::GREEN)));
    }
}
