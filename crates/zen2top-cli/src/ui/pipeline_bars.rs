//! Shared pipeline visualization primitives. Geometry is in cycles or slots,
//! never a mixture of the two.
use std::fmt::{self, Write};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    Frame,
};

use super::chrome::Theme;

pub(super) const FE: Color = Color::Rgb(0x5e, 0xc4, 0xf2);
pub(super) const BE_HI: Color = Color::Rgb(0x52, 0x18, 0x1c);
pub(super) const OVL_HI: Color = Color::Rgb(0x4a, 0x28, 0x5c);
pub(super) const HELD: Color = Color::Rgb(0x75, 0x5b, 0x89);
pub(super) const TRACK: Color = Color::Rgb(0x0c, 0x0e, 0x13);

fn valid(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
}

fn columns(pct: Option<f64>, width: u16) -> u16 {
    valid(pct).map_or(0, |p| (p * f64::from(width) / 100.0).round() as u16)
}

// Inline numeric labels contain ASCII only. Keep formatting on the stack
// instead of allocating strings for every bar on every frame.
struct Label {
    bytes: [u8; 64],
    len: usize,
}

impl Write for Label {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        let dest = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        dest.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn inline(
    buf: &mut Buffer,
    area: Rect,
    start: u16,
    end: u16,
    color: Color,
    args: fmt::Arguments<'_>,
) -> bool {
    inline_with_tick(buf, area, start, end, color, args, None)
}

fn inline_with_tick(
    buf: &mut Buffer,
    area: Rect,
    start: u16,
    end: u16,
    color: Color,
    args: fmt::Arguments<'_>,
    tick: Option<u16>,
) -> bool {
    let mut label = Label {
        bytes: [0; 64],
        len: 0,
    };
    if label.write_fmt(args).is_err() {
        return false;
    }
    let Ok(s) = std::str::from_utf8(&label.bytes[..label.len]) else {
        return false;
    };
    let available = end.saturating_sub(start);
    if s.len() > usize::from(available) || !s.is_ascii() {
        return false;
    }
    let len = s.len() as u16;
    let mut left = start + (available - len) / 2;
    if let Some(tick) = tick.filter(|t| *t >= left && *t < left + len) {
        if tick.saturating_sub(start) >= len {
            left = tick - len;
        } else if end.saturating_sub(tick + 1) >= len {
            left = tick + 1;
        } else {
            // The marker takes precedence over an optional inline label.
            return false;
        }
    }
    let y = area.y + area.height.saturating_sub(1) / 2;
    for (i, ch) in s.chars().enumerate() {
        buf[(area.x + left + i as u16, y)]
            .set_char(ch)
            .set_style(Style::default().fg(color).add_modifier(Modifier::BOLD));
    }
    true
}

fn paint(buf: &mut Buffer, area: Rect, x: u16, symbol: &str, fg: Color, bg: Color) {
    for y in area.y..area.bottom() {
        buf[(area.x + x, y)]
            .set_symbol(symbol)
            .set_fg(fg)
            .set_bg(bg);
    }
}

/// Opposing bars on one common 0..100 cycle ruler. The purple intersection is
/// a graphical collision, not a measured joint-stall event.
pub(super) fn render_opposing_stall_bar(
    frame: &mut Frame,
    area: Rect,
    fe: Option<f64>,
    lo: Option<f64>,
    hi: Option<f64>,
) {
    if area.is_empty() {
        return;
    }
    let w = area.width;
    let fe_end = columns(fe, w);
    let lo_start = w - columns(lo, w);
    let hi_start = (w - columns(hi, w)).min(lo_start);
    let buf = frame.buffer_mut();
    for x in 0..w {
        let (symbol, fg, bg) = match (x < fe_end, x >= lo_start, x >= hi_start) {
            (true, true, _) => ("▒", Theme::FG_BRIGHT, Theme::MAGENTA),
            (true, false, true) => ("░", FE, OVL_HI),
            (true, false, false) => (" ", TRACK, FE),
            (false, true, _) => (" ", TRACK, Theme::RED),
            (false, false, true) => ("▒", Theme::RED, BE_HI),
            _ => ("·", Theme::FG_MUTED, TRACK),
        };
        paint(buf, area, x, symbol, fg, bg);
    }
    if let Some(fe) = valid(fe) {
        inline(
            buf,
            area,
            0,
            fe_end.min(hi_start),
            TRACK,
            format_args!("FE {fe:.0}%"),
        );
        if let Some(lo) = valid(lo) {
            let overlap = (fe + lo - 100.0).max(0.0);
            if overlap > 0.0 {
                inline(
                    buf,
                    area,
                    lo_start,
                    fe_end,
                    Theme::FG_BRIGHT,
                    format_args!("OVL {overlap:.0}%"),
                );
            }
        }
    }
    if let Some(lo) = valid(lo) {
        inline(
            buf,
            area,
            lo_start.max(fe_end),
            w,
            TRACK,
            format_args!("BE {lo:.0}%"),
        );
    }
}

/// Additive slot budget. Missing flush leaves the tail unmeasured rather than
/// implying a measured zero or a measured undispatched percentage.
pub(super) fn render_slot_budget_bar(
    frame: &mut Frame,
    area: Rect,
    ret: Option<f64>,
    flush: Option<f64>,
    held: bool,
) {
    if area.is_empty() {
        return;
    }
    let ret = valid(ret);
    let flush = valid(flush).filter(|f| ret.is_some_and(|r| r + f <= 100.0 + 1e-9));
    let w = area.width;
    let ret_end = columns(ret, w);
    let flush_end = columns(ret.zip(flush).map(|(r, f)| (r + f).min(100.0)), w).max(ret_end);
    let complete = ret.is_some() && flush.is_some();
    let ceil = ret.map(|_| columns(Some(55.0), w).min(w - 1));
    let buf = frame.buffer_mut();
    for x in 0..w {
        let (symbol, fg, bg) = if x < ret_end {
            (" ", TRACK, Theme::GREEN)
        } else if x < flush_end {
            (" ", TRACK, if held { HELD } else { Theme::MAGENTA })
        } else if complete {
            ("░", Theme::FG_MUTED, Theme::BG_ELEV)
        } else {
            ("·", Theme::FG_MUTED, TRACK)
        };
        paint(buf, area, x, symbol, fg, bg);
    }
    if let Some(r) = ret {
        inline_with_tick(
            buf,
            area,
            0,
            ret_end,
            TRACK,
            format_args!("Ret {r:.1}%"),
            ceil,
        );
    }
    if let (Some(r), Some(f)) = (ret, flush) {
        let prefix = if held { "~" } else { "" };
        let fitted = inline_with_tick(
            buf,
            area,
            ret_end,
            flush_end,
            TRACK,
            format_args!("{prefix}Fl {f:.1}%"),
            ceil,
        ) || inline_with_tick(
            buf,
            area,
            ret_end,
            flush_end,
            TRACK,
            format_args!("{prefix}{f:.1}%"),
            ceil,
        ) || (f == 0.0 || f >= 0.5)
            && inline_with_tick(
                buf,
                area,
                ret_end,
                flush_end,
                TRACK,
                format_args!("{prefix}{f:.0}%"),
                ceil,
            );
        // If even a compact percentage cannot fit, label the narrow purple
        // segment just to its right, without increasing its measured width.
        // Both views also show the exact percentage in their slot heading.
        let mut tail_start = flush_end;
        if !fitted && w.saturating_sub(flush_end) >= 12 {
            let label_end = flush_end + 12;
            if inline_with_tick(
                buf,
                area,
                flush_end,
                label_end,
                Theme::MAGENTA,
                format_args!("{prefix}Fl {f:.1}%"),
                ceil,
            ) {
                tail_start = label_end;
            }
        }
        let undisp = (100.0 - r - f).max(0.0);
        inline_with_tick(
            buf,
            area,
            tail_start,
            w,
            Theme::FG_DIM,
            format_args!("Undispatched {undisp:.1}%"),
            ceil,
        );
    } else {
        inline_with_tick(
            buf,
            area,
            ret_end,
            w,
            Theme::FG_DIM,
            format_args!("Unmeasured"),
            ceil,
        );
    }
    // Practical-workload guide, not a hardware limit. Keep the marker visible
    // without overwriting numeric text at small terminal widths.
    if let Some(ceil) = ceil {
        for y in area.y..area.bottom() {
            let cell = &mut buf[(area.x + ceil, y)];
            let tick_color = if cell.bg == Theme::GREEN {
                TRACK
            } else {
                Theme::GREEN
            };
            cell.set_symbol("┃").set_fg(tick_color);
        }
    }
}

/// Independent resource rate or backend uncertainty range on a 0..100 ruler.
pub(super) fn render_cycle_range_bar(
    frame: &mut Frame,
    area: Rect,
    lo: Option<f64>,
    hi: Option<f64>,
    color: Color,
) {
    if area.is_empty() {
        return;
    }
    let lo_end = columns(lo, area.width);
    let hi_end = columns(hi, area.width).max(lo_end);
    let buf = frame.buffer_mut();
    for x in 0..area.width {
        let (sym, fg, bg) = if x < lo_end {
            ("█", color, TRACK)
        } else if x < hi_end {
            ("▒", color, BE_HI)
        } else {
            ("·", Theme::FG_MUTED, TRACK)
        };
        paint(buf, area, x, sym, fg, bg);
    }
}

/// Qualitative evidence only. Never assign exact lost slots to FE or BE, or
/// treat unavailable evidence as a measured zero.
pub(super) fn undispatched_cue(
    ret: Option<f64>,
    undisp: Option<f64>,
    fe: Option<f64>,
    be_lo: Option<f64>,
) -> &'static str {
    let (Some(ret), Some(undisp)) = (valid(ret), valid(undisp)) else {
        return "Slot budget unmeasured (need exact retiring + dispatch)";
    };
    let (Some(fe), Some(be)) = (valid(fe), valid(be_lo)) else {
        return "FE/BE evidence incomplete";
    };
    if fe.max(be) < 20.0 && undisp <= 55.0 && ret >= 40.0 {
        "Low stalls · consistent with normal sub-6 width"
    } else if be >= 25.0 && be >= fe * 1.8 {
        "Backend pressure dominates observed stalls"
    } else if fe >= 25.0 && fe >= be * 1.8 {
        "Frontend starvation dominates observed stalls"
    } else if fe >= 20.0 && be >= 20.0 {
        "Mixed FE + BE pressure"
    } else {
        "Partial-width / serial dependencies possible"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn overlap_uses_true_common_ruler_and_keeps_bounds() {
        let mut t = Terminal::new(TestBackend::new(100, 1)).unwrap();
        t.draw(|f| render_opposing_stall_bar(f, f.area(), Some(62.0), Some(54.0), Some(72.0)))
            .unwrap();
        let b = t.backend().buffer();
        assert_eq!(b[(0, 0)].bg, FE);
        assert_eq!(b[(28, 0)].bg, OVL_HI);
        assert_eq!(b[(46, 0)].bg, Theme::MAGENTA);
        assert_eq!(b[(61, 0)].bg, Theme::MAGENTA);
        assert_eq!(b[(62, 0)].bg, Theme::RED);
    }

    #[test]
    fn missing_data_is_neutral_and_cue_requires_evidence() {
        let mut t = Terminal::new(TestBackend::new(100, 1)).unwrap();
        t.draw(|f| render_opposing_stall_bar(f, f.area(), None, None, None))
            .unwrap();
        assert!((0..100).all(|x| t.backend().buffer()[(x, 0)].bg == TRACK));
        assert_eq!(
            undispatched_cue(Some(50.0), Some(45.0), None, Some(0.0)),
            "FE/BE evidence incomplete"
        );
    }

    #[test]
    fn slot_budget_rounds_cumulative_boundaries() {
        let mut t = Terminal::new(TestBackend::new(100, 1)).unwrap();
        t.draw(|f| render_slot_budget_bar(f, f.area(), Some(14.0), Some(5.4), false))
            .unwrap();
        let b = t.backend().buffer();
        assert_eq!(b[(13, 0)].bg, Theme::GREEN);
        assert_eq!(b[(14, 0)].bg, Theme::MAGENTA);
        assert_eq!(b[(18, 0)].bg, Theme::MAGENTA);
        assert_eq!(b[(19, 0)].bg, Theme::BG_ELEV);
        assert_eq!(b[(55, 0)].symbol(), "┃");
    }

    #[test]
    fn narrow_flush_label_keeps_percentage_without_distorting_bar() {
        for (flush, expected) in [(5.0, "5.0%"), (2.0, "2%")] {
            let mut t = Terminal::new(TestBackend::new(100, 1)).unwrap();
            t.draw(|f| render_slot_budget_bar(f, f.area(), Some(14.0), Some(flush), false))
                .unwrap();
            let b = t.backend().buffer();
            let end = 14 + flush as u16;
            let label: String = (14..end).map(|x| b[(x, 0)].symbol()).collect();
            assert!(label.contains(expected), "{label:?}");
            assert!((14..end).all(|x| b[(x, 0)].bg == Theme::MAGENTA));
            assert_eq!(b[(end, 0)].bg, Theme::BG_ELEV);
        }
        let mut t = Terminal::new(TestBackend::new(100, 1)).unwrap();
        t.draw(|f| render_slot_budget_bar(f, f.area(), Some(14.0), Some(1.0), true))
            .unwrap();
        let b = t.backend().buffer();
        let label: String = (15..27).map(|x| b[(x, 0)].symbol()).collect();
        assert!(label.contains("~Fl 1.0%"), "{label:?}");
        assert_eq!(b[(14, 0)].bg, HELD);
        assert_eq!(b[(15, 0)].bg, Theme::BG_ELEV);
        assert_eq!(b[(55, 0)].symbol(), "┃");
    }
}
