//! Pixel layout shared by the GPUI painter and deterministic replay tests.
//! Coordinates are logical pixels at the default font scale.
use super::*;
use gpui::{
    point, px, size, BorderStyle, Bounds, PathBuilder, Pixels, SharedString, TextAlign, TextRun,
    Window,
};
use std::cell::OnceCell;
use zen2top_platform::core::metrics::RingBuffer;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Box2(pub f32, pub f32, pub f32, pub f32);
impl Box2 {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
    fn bounds(self, z: f32) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.0 * z), px(self.1 * z)),
            size(px(self.2.max(0.) * z), px(self.3.max(0.) * z)),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Action {
    Key(KeyCode),
    Metric(&'static str),
    Pipeline(usize),
    Select(usize),
    Module(usize),
    Process(u32, Option<u64>),
    Interval(usize),
    Pack(usize),
    Etw(usize),
    Ibs(usize),
    Scope(CoreScopeFilter),
    Scroll(usize),
    Copy,
    Pause,
}
pub(super) fn key(c: char) -> Action {
    Action::Key(KeyCode::Char(c))
}
pub(super) struct Hit {
    pub rect: Box2,
    pub action: Action,
    pub hint: String,
}

struct Label {
    rect: Box2,
    text: SharedString,
    color: Color,
    bold: bool,
    align: TextAlign,
    size: f32,
    shaped: OnceCell<gpui::ShapedLine>,
}
enum Draw {
    Fill(Box2, Color),
    FillRgba(Box2, gpui::Rgba),
    BoxQuad {
        rect: Box2,
        bg: Option<gpui::Rgba>,
        border: Option<gpui::Rgba>,
        radius: f32,
    },
    Hatch(Box2, Color, Color),
    Rule(Box2),
    Line(Box2, Color),
    Text(Box<Label>),
    FillPath(gpui::Path, gpui::Rgba),
    Trace(gpui::Path, Color),
}

pub(super) struct Series<'a>(pub &'static str, pub Option<&'a RingBuffer>, pub Color);

pub(super) struct Band<'a> {
    pub label: &'static str,
    pub lower: Option<&'a RingBuffer>,
    pub upper: Option<&'a RingBuffer>,
    pub fill: gpui::Rgba,
    pub stroke: Color,
}

pub(super) struct PlotOptions {
    pub baseline: Option<f64>,
    pub floor: f64,
    pub unit_suffix: &'static str,
    pub axis_decimals: usize,
    pub fixed_max: Option<f64>,
}

impl Default for PlotOptions {
    fn default() -> Self {
        Self {
            baseline: None,
            floor: 1.0,
            unit_suffix: "",
            axis_decimals: 2,
            fixed_max: None,
        }
    }
}

struct Plot {
    rect: Box2,
    lines: Vec<(&'static str, Vec<Option<f64>>)>,
    count: usize,
}
impl Plot {
    fn readout(&self, idx: usize) -> String {
        let mut s = format!("Sample {} / {}", idx + 1, self.count);
        for (name, vs) in &self.lines {
            let v = idx
                .checked_sub(self.count - vs.len())
                .and_then(|i| vs.get(i))
                .copied()
                .flatten();
            s += &format!(
                "   {name} {}",
                v.map_or_else(|| "gap".into(), |x| format!("{x:.5}"))
            );
        }
        s
    }
    fn sample(&self, x: f32) -> usize {
        (((x - self.rect.0) / self.rect.2).clamp(0., 1.) * self.count.saturating_sub(1) as f32)
            .round() as usize
    }
}
pub(super) struct Scene {
    pub w: f32,
    pub h: f32,
    pub z: f32,
    pub cw: f32,
    pub dpi: f32,
    pub first_row: usize,
    shapes: Vec<Draw>,
    pub hits: Vec<Hit>,
    plots: Vec<Plot>,
    pub scroll: Option<(Box2, usize)>,
    pub selected: String,
    pub review: Option<Rect>,
    painted: std::cell::Cell<bool>,
    review_labels: std::ops::Range<usize>,
}
pub(super) fn value(v: Option<f64>) -> String {
    v.filter(|x| x.is_finite())
        .map_or_else(|| "N/A".into(), |x| format!("{x:.2}"))
}
pub(super) fn rgb(c: Color) -> gpui::Rgba {
    match c {
        Color::Rgb(r, g, b) => gpui::rgb(u32::from_be_bytes([0, r, g, b])),
        _ => gpui::rgb(0xd6dbe3),
    }
}
pub(super) fn rgba_alpha(c: Color, alpha: f32) -> gpui::Rgba {
    let a = alpha.clamp(0., 1.);
    match c {
        Color::Rgb(r, g, b) => gpui::Rgba {
            r: r as f32 / 255.,
            g: g as f32 / 255.,
            b: b as f32 / 255.,
            a,
        },
        _ => gpui::Rgba {
            r: 0xd6 as f32 / 255.,
            g: 0xdb as f32 / 255.,
            b: 0xe3 as f32 / 255.,
            a,
        },
    }
}
pub(super) fn shape(
    text: SharedString,
    color: Color,
    bold: bool,
    family: &'static str,
    z: f32,
    win: &Window,
) -> gpui::ShapedLine {
    shape_sized(text, color, bold, 13., family, z, win)
}
pub(super) fn shape_sized(
    text: SharedString,
    color: Color,
    bold: bool,
    size: f32,
    family: &'static str,
    z: f32,
    win: &Window,
) -> gpui::ShapedLine {
    let mut font = gpui::font(family);
    if bold {
        font.weight = gpui::FontWeight::BOLD;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: rgb(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    win.text_system()
        .shape_line(text, px(size * z), &[run], None)
}
impl Scene {
    pub fn new(w: f32, h: f32, z: f32, cw: f32) -> Self {
        Self {
            w,
            h,
            z,
            cw,
            dpi: 1.,
            first_row: 0,
            shapes: Vec::with_capacity(200),
            hits: Vec::with_capacity(64),
            plots: vec![],
            scroll: None,
            selected: String::new(),
            review: None,
            painted: false.into(),
            review_labels: 0..0,
        }
    }
    pub fn fill(&mut self, r: Box2, c: Color) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::Fill(r, c))
        }
    }
    pub fn fill_rgba(&mut self, r: Box2, c: gpui::Rgba) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::FillRgba(r, c))
        }
    }
    pub fn panel(&mut self, r: Box2, bg: Color, border: Color, radius: f32) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::BoxQuad {
                rect: r,
                bg: Some(rgb(bg)),
                border: Some(rgb(border)),
                radius,
            })
        }
    }
    pub fn outline_box(&mut self, r: Box2, border: Color, radius: f32) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::BoxQuad {
                rect: r,
                bg: None,
                border: Some(rgb(border)),
                radius,
            })
        }
    }
    pub fn hatch(&mut self, r: Box2, bg: Color, stripe: Color) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::Hatch(r, bg, stripe))
        }
    }
    pub fn rule(&mut self, y: f32) {
        self.shapes.push(Draw::Rule(Box2(0., y, self.w, 0.)))
    }
    pub fn h_line(&mut self, x: f32, y: f32, w: f32, c: Color) {
        if w > 0. {
            self.shapes.push(Draw::Line(Box2(x, y, w, 1.), c))
        }
    }
    pub fn divider(&mut self, x: f32, y: f32, h: f32) {
        self.shapes.push(Draw::Rule(Box2(x, y, 0., h)))
    }
    pub fn badge(&mut self, x: f32, y: f32, text: &str, fg: Color, bg: Color) -> f32 {
        let width = text.chars().count() as f32 * (self.cw * 0.92) + 12.;
        self.shapes.push(Draw::BoxQuad {
            rect: Box2(x, y, width, 17.),
            bg: Some(rgb(bg)),
            border: None,
            radius: 2.,
        });
        self.text_ex(
            Box2(x + 2., y - 0.5, width - 4., 18.),
            text,
            fg,
            true,
            TextAlign::Center,
            11.5,
        );
        width
    }
    pub fn text(&mut self, x: f32, y: f32, w: f32, s: impl Into<String>, c: Color) {
        self.text_styled(x, y, w, s, c, c == T::FG_BRIGHT);
    }
    pub fn text_styled(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        s: impl Into<String>,
        c: Color,
        bold: bool,
    ) {
        self.text_ex(Box2(x, y, w, 18.), s, c, bold, TextAlign::Left, 13.);
    }
    pub fn text_right(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        s: impl Into<String>,
        c: Color,
        bold: bool,
    ) {
        self.text_ex(Box2(x, y, w, 18.), s, c, bold, TextAlign::Right, 13.);
    }
    pub fn text_small(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        s: impl Into<String>,
        c: Color,
        align: TextAlign,
    ) {
        self.text_ex(Box2(x, y, w, 16.), s, c, false, align, 11.5);
    }
    pub fn text_ex(
        &mut self,
        rect: Box2,
        s: impl Into<String>,
        c: Color,
        bold: bool,
        align: TextAlign,
        size: f32,
    ) {
        if rect.2 <= 0. {
            return;
        }
        let mut text = s.into();
        if text.contains(['\n', '\r', '\t']) {
            text = text.replace(['\n', '\r', '\t'], " ");
        }
        if text.is_empty() {
            return;
        }
        self.shapes.push(Draw::Text(Box::new(Label {
            rect,
            text: text.into(),
            color: c,
            bold,
            align,
            size,
            shaped: OnceCell::new(),
        })))
    }
    pub fn hit(&mut self, rect: Box2, action: Action, hint: impl Into<String>) {
        self.hits.push(Hit {
            rect,
            action,
            hint: hint.into(),
        })
    }
    pub fn button(&mut self, x: f32, y: f32, w: f32, label: &str, c: Color, a: Action) {
        if w <= 9. {
            return;
        }
        self.text(x + 5., y + 2., w - 9., label, c);
        self.hit(Box2(x, y, w, 22.), a, label)
    }
    pub fn buttons(&mut self, x: f32, y: f32, items: &[(char, &str)]) -> f32 {
        let mut left = x;
        for &(k, label) in items {
            let width = label.chars().count() as f32 * self.cw + 17.;
            self.button(left, y, width, label, T::CYAN, key(k));
            left += width;
        }
        left
    }
    pub fn key_buttons(
        &mut self,
        x: f32,
        y: f32,
        items: &[(char, &str, &str)],
        active_key: Option<char>,
    ) -> f32 {
        let mut left = x;
        for &(k, keycap, label) in items {
            let active = active_key == Some(k);
            let kw = keycap.chars().count() as f32 * self.cw;
            let lw = label.chars().count() as f32 * self.cw;
            let total = kw + 5. + lw + 16.;
            if active {
                self.fill(Box2(left + 1., y + 1., total - 4., 20.), T::BG_SELECT);
            }
            self.text_styled(
                left + 6.,
                y + 2.,
                kw + 4.,
                keycap,
                if active { T::CYAN } else { T::FG_BRIGHT },
                true,
            );
            self.text_styled(
                left + 6. + kw + 5.,
                y + 2.,
                lw + 4.,
                label,
                if active { T::FG_BRIGHT } else { T::FG_DIM },
                false,
            );
            self.hit(
                Box2(left, y, total, 22.),
                key(k),
                format!("{keycap} {label}"),
            );
            left += total;
        }
        left
    }
    pub fn row(&mut self, y: f32, label: impl Into<String>, a: Action, selected: bool) {
        let label = label.into();
        let area = Box2(6., y, self.w - 24., 20.);
        if selected {
            self.fill(area, T::BG_SELECT);
            self.selected.clone_from(&label)
        }
        self.hit(area, a, &label);
        self.text(
            12.,
            y + 1.,
            self.w - 34.,
            label,
            if selected { T::FG_BRIGHT } else { T::FG },
        );
    }
    /// Only materialize the visible interval, including during scrollbar drags.
    pub fn range(
        &mut self,
        y: f32,
        h: f32,
        count: usize,
        selected: usize,
    ) -> std::ops::Range<usize> {
        let cap = (h / 20.).floor().max(0.) as usize;
        let start = selected
            .saturating_sub(cap.saturating_sub(1))
            .max(self.first_row.min(selected))
            .min(count.saturating_sub(cap));
        self.first_row = start;
        if count > cap && cap > 0 {
            let rect = Box2(self.w - 12., y, 12., h);
            self.scroll = Some((rect, count));
            self.fill(rect, T::BG_ELEV);
            let thumb = (h * cap as f32 / count as f32).max(10.).min(h);
            self.fill(
                Box2(
                    rect.0 + 2.,
                    y + (h - thumb) * start as f32 / (count - cap) as f32,
                    8.,
                    thumb,
                ),
                T::FG_DIM,
            );
        }
        start..(start + cap).min(count)
    }
    pub fn meter(&mut self, r: Box2, percent: Option<f64>, color: Color) {
        self.fill(r, T::BG_ROW_HI);
        if let Some(p) = percent.filter(|v| v.is_finite()) {
            self.fill(
                Box2(r.0, r.1, r.2 * (p / 100.).clamp(0., 1.) as f32, r.3),
                color,
            )
        }
    }
    pub fn plot(
        &mut self,
        area: Box2,
        title: &str,
        series: &[Series<'_>],
        baseline: Option<f64>,
        floor: f64,
    ) {
        self.plot_with_bands(
            area,
            title,
            series,
            &[],
            PlotOptions {
                baseline,
                floor,
                ..Default::default()
            },
        );
    }
    pub fn plot_with_bands(
        &mut self,
        area: Box2,
        title: &str,
        series: &[Series<'_>],
        bands: &[Band<'_>],
        opts: PlotOptions,
    ) {
        let Box2(x, y, w, h) = area;
        if h < 52. || w < 60. {
            return;
        }
        let mut max = opts.floor.max(opts.baseline.unwrap_or(0.));
        let mut count = 0usize;
        let mut lines: Vec<(&'static str, Vec<Option<f64>>)> = Vec::new();
        type BandSamples = (Vec<Option<f64>>, Vec<Option<f64>>);
        let mut band_data: Vec<BandSamples> = Vec::new();

        for Series(name, history, _) in series {
            let vals: Vec<_> = history.map_or_else(Vec::new, |r| r.iter().collect());
            for v in vals.iter().flatten() {
                max = max.max(*v);
            }
            count = count.max(vals.len());
            lines.push((*name, vals));
        }
        for band in bands {
            let lo: Vec<_> = band.lower.map_or_else(Vec::new, |r| r.iter().collect());
            let hi: Vec<_> = band.upper.map_or_else(Vec::new, |r| r.iter().collect());
            for v in lo.iter().chain(hi.iter()).flatten() {
                max = max.max(*v);
            }
            count = count.max(lo.len()).max(hi.len());
            band_data.push((lo, hi));
        }
        if let Some(fm) = opts.fixed_max {
            max = fm;
        }
        max = max.max(0.001);

        let avg = series
            .first()
            .and_then(|s| s.1)
            .or_else(|| bands.first().and_then(|b| b.lower))
            .and_then(RingBuffer::mean);

        let title_width = (title.chars().count() as f32 * self.cw + 18.).min(w * 0.50);
        self.text_styled(
            x + 10.,
            y + 4.,
            title_width - 10.,
            title,
            T::FG_BRIGHT,
            true,
        );

        let mut cursor = x + title_width;
        let cw = self.cw;
        let draw_legend =
            |scene: &mut Scene, cursor: &mut f32, label: String, color: Color, optional: bool| {
                let width = label.chars().count() as f32 * cw + 4.;
                let remaining = x + w - 8. - *cursor;
                if !optional || width <= remaining {
                    scene.text_styled(*cursor, y + 4., remaining.min(width), label, color, false);
                    *cursor += width + 10.;
                }
            };
        for ((name, vs), s) in lines.iter().zip(series) {
            let latest = vs.last().copied().flatten();
            let text = if name.is_empty() {
                value(latest)
            } else {
                format!("{name} {}{}", value(latest), opts.unit_suffix)
            };
            draw_legend(self, &mut cursor, text, s.2, false);
        }
        for (band, (lo, hi)) in bands.iter().zip(&band_data) {
            let lo_v = lo.last().copied().flatten().filter(|v| v.is_finite());
            let hi_v = hi.last().copied().flatten().filter(|v| v.is_finite());
            let label = match (lo_v, hi_v) {
                (Some(l), Some(u)) if u >= l => {
                    format!("{} {l:.1}-{u:.1}{}", band.label, opts.unit_suffix)
                }
                (Some(l), _) => format!("{} {l:.1}{}", band.label, opts.unit_suffix),
                _ => format!("{} N/A", band.label),
            };
            let lw = label.chars().count() as f32 * cw + 4.;
            if cursor + 14. + lw <= x + w - 4. {
                self.fill_rgba(Box2(cursor, y + 8., 10., 8.), band.fill);
                self.fill(Box2(cursor, y + 14., 10., 2.), band.stroke);
                cursor += 14.;
            }
            draw_legend(self, &mut cursor, label, band.stroke, false);
        }
        if let Some(b) = opts.baseline {
            draw_legend(self, &mut cursor, format!("base {b:.2}"), T::BLUE, true);
        }
        if let Some(a) = avg {
            draw_legend(self, &mut cursor, format!("avg {a:.2}"), T::FG_DIM, true);
        }

        let r = Box2(x + 60., y + 30., w - 74., h - 44.);
        if r.2 < 2. {
            return;
        }
        // Subtle recessed plot well.
        self.panel(
            r,
            Color::Rgb(0x0d, 0x10, 0x15),
            Color::Rgb(0x1f, 0x25, 0x31),
            2.,
        );
        let ypos = |v: f64| r.1 + r.3 * (1. - (v / max).clamp(0., 1.) as f32);
        let prec = opts.axis_decimals;
        for f in [0., 0.5, 1.] {
            if r.3 < 38. && f == 0.5 || r.3 < 19. && f == 0. {
                continue;
            }
            let yy = ypos(max * f);
            self.text_small(
                x + 6.,
                yy - 8.,
                49.,
                format!("{:.prec$}{}", max * f, opts.unit_suffix),
                T::FG_DIM,
                TextAlign::Right,
            );
            if f > 0. && f < 1. {
                self.h_line(r.0 + 1., yy, r.2 - 2., Color::Rgb(0x1d, 0x22, 0x2c));
            }
        }
        if let Some(v) = avg {
            self.fill_rgba(
                Box2(r.0 + 1., ypos(v), r.2 - 2., 0.85),
                rgba_alpha(T::FG_MUTED, 0.85),
            );
        }
        if let Some(v) = opts.baseline {
            let mut bx = r.0 + 1.;
            while bx < r.0 + r.2 - 2. {
                let sw = (r.0 + r.2 - 2. - bx).min(5.);
                self.fill(Box2(bx, ypos(v), sw, 1.), T::BLUE);
                bx += 10.;
            }
        }

        // Paint shaded uncertainty area bands FIRST so lines sit crisply on top.
        let mut has_any_data = lines.iter().any(|(_, vs)| vs.iter().any(Option::is_some));
        for (band, (lo, hi)) in bands.iter().zip(band_data) {
            let lo_pad = count.saturating_sub(lo.len());
            let hi_pad = count.saturating_sub(hi.len());
            let lo_at = |idx: usize| -> Option<f64> {
                idx.checked_sub(lo_pad)
                    .and_then(|i| lo.get(i))
                    .copied()
                    .flatten()
                    .filter(|v| v.is_finite())
            };
            let hi_at = |idx: usize| -> Option<f64> {
                idx.checked_sub(hi_pad)
                    .and_then(|i| hi.get(i))
                    .copied()
                    .flatten()
                    .filter(|v| v.is_finite())
            };
            if lo.iter().any(Option::is_some) || hi.iter().any(Option::is_some) {
                has_any_data = true;
            }
            // Filled polygon along contiguous valid [lo..hi] runs (no upper stroke!).
            let mut run_start: Option<usize> = None;
            let flush_run = |scene: &mut Scene, start: usize, end: usize, fill: gpui::Rgba| {
                if end < start {
                    return;
                }
                if start == end {
                    let (Some(lv), Some(hv)) = (lo_at(start), hi_at(start)) else {
                        return;
                    };
                    let px_x = r.0 + r.2 * sample_fraction(start, count);
                    let top = ypos(hv);
                    let bot = ypos(lv);
                    scene.fill_rgba(Box2(px_x - 1.5, top, 3., (bot - top).max(2.)), fill);
                    return;
                }
                let mut poly = PathBuilder::fill();
                let mut started = false;
                for i in start..=end {
                    if let Some(hv) = hi_at(i) {
                        let pt = point(
                            px((r.0 + r.2 * sample_fraction(i, count)) * scene.z),
                            px(ypos(hv) * scene.z),
                        );
                        if !started {
                            poly.move_to(pt);
                            started = true;
                        } else {
                            poly.line_to(pt);
                        }
                    }
                }
                for i in (start..=end).rev() {
                    if let Some(lv) = lo_at(i) {
                        let pt = point(
                            px((r.0 + r.2 * sample_fraction(i, count)) * scene.z),
                            px(ypos(lv) * scene.z),
                        );
                        poly.line_to(pt);
                    }
                }
                poly.close();
                if started {
                    if let Ok(path) = poly.build() {
                        scene.shapes.push(Draw::FillPath(path, fill));
                    }
                }
            };
            for i in 0..count {
                let paired = lo_at(i).zip(hi_at(i)).is_some_and(|(l, h)| h >= l);
                if paired {
                    if run_start.is_none() {
                        run_start = Some(i);
                    }
                } else if let Some(s) = run_start.take() {
                    flush_run(self, s, i - 1, band.fill);
                }
            }
            if let Some(s) = run_start.take() {
                flush_run(self, s, count - 1, band.fill);
            }

            // Stroke ONLY the lower bound line (crisp 1.8px).
            self.stroke_samples(&lo, lo_pad, count, (r, band.stroke, 1.8), ypos);

            // Preserve both lower and upper vectors for hover readout & replay tests.
            lines.push((band.label, lo));
            lines.push(("hi", hi));
        }

        // Regular series lines.
        for ((_, vals), s) in lines.iter().take(series.len()).zip(series) {
            let pad = count.saturating_sub(vals.len());
            self.stroke_samples(vals, pad, count, (r, s.2, 1.7), ypos);
        }

        if !has_any_data {
            self.text_small(
                r.0 + 8.,
                r.1 + r.3 * 0.5 - 8.,
                r.2 - 16.,
                "Waiting for measurements",
                T::FG_DIM,
                TextAlign::Center,
            );
        }
        if count > 0 {
            self.plots.push(Plot {
                rect: r,
                lines,
                count,
            });
        }
    }
    fn stroke_samples(
        &mut self,
        vals: &[Option<f64>],
        pad: usize,
        count: usize,
        style: (Box2, Color, f32),
        ypos: impl Fn(f64) -> f32,
    ) {
        let (r, color, width) = style;
        let mut path = PathBuilder::stroke(px(width * self.z));
        let mut has_lines = false;
        for (i, v) in vals.iter().enumerate() {
            let Some(v) = v.filter(|x| x.is_finite()) else {
                continue;
            };
            let px_x = r.0 + r.2 * sample_fraction(i + pad, count);
            let px_y = ypos(v);
            let p = point(px(px_x * self.z), px(px_y * self.z));
            if i > 0 && vals[i - 1].is_some_and(f64::is_finite) {
                path.line_to(p);
                has_lines = true;
            } else if vals
                .get(i + 1)
                .is_some_and(|n| n.is_some_and(f64::is_finite))
            {
                path.move_to(p);
            } else {
                self.fill(Box2(px_x - 1.5, px_y - 1.5, 3., 3.), color);
            }
        }
        if has_lines {
            if let Ok(p) = path.build() {
                self.shapes.push(Draw::Trace(p, color))
            }
        }
    }
    pub fn reviewed_area(&self, visible: bool, current_size: bool) -> Option<Rect> {
        self.review
            .filter(|_| visible && current_size && self.painted.get())
    }
    pub fn start_review(&mut self, area: Rect) {
        self.review = Some(area);
        self.review_labels = self.shapes.len()..usize::MAX;
    }
    pub fn finish_review(&mut self) {
        self.review_labels.end = self.shapes.len();
    }
    pub fn begin_dialog(&mut self) {
        self.hits.clear();
        self.plots.clear();
        self.scroll = None;
        self.selected.clear();
        self.review_labels = self.shapes.len()..usize::MAX;
    }
    pub fn hover(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        if let Some(i) = self.plots.iter().position(|p| p.rect.contains(x, y)) {
            return Some((self.hits.len() + i, self.plots[i].sample(x)));
        }
        self.hits
            .iter()
            .rposition(|h| h.rect.contains(x, y))
            .map(|i| (i, 0))
    }
    pub fn copy_text(&self, hover: Option<(usize, usize)>) -> String {
        if let Some((i, idx)) = hover {
            if let Some(h) = self.hits.get(i) {
                return h.hint.clone();
            }
            if let Some(plot) = self.plots.get(i - self.hits.len()) {
                return plot.readout(idx);
            }
        }
        self.selected.clone()
    }
    fn paint_label(
        &self,
        l: &Label,
        family: &'static str,
        win: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        let line = l.shaped.get_or_init(|| {
            shape_sized(l.text.clone(), l.color, l.bold, l.size, family, self.z, win)
        });
        let bounds = l.rect.bounds(self.z);
        let fits = line.width <= bounds.size.width + px(0.5);
        let origin_x = if fits {
            match l.align {
                TextAlign::Left => bounds.origin.x,
                TextAlign::Center => bounds.origin.x + (bounds.size.width - line.width) * 0.5,
                TextAlign::Right => bounds.origin.x + bounds.size.width - line.width,
            }
        } else {
            bounds.origin.x
        };
        let origin = point(origin_x, bounds.origin.y);
        let mask = (!fits).then_some(gpui::ContentMask { bounds });
        let painted = win
            .with_content_mask(mask, |win| {
                line.paint(origin, bounds.size.height, TextAlign::Left, None, win, cx)
            })
            .is_ok();
        fits && painted
            && l.rect.0 >= 0.
            && l.rect.0 + f32::from(line.width) / self.z <= self.w
            && l.rect.1 >= 0.
            && l.rect.1 + l.size <= self.h + 5.
    }
    pub fn paint(
        &self,
        family: &'static str,
        hover: Option<(usize, usize)>,
        win: &mut Window,
        cx: &mut gpui::App,
    ) {
        if !win.is_visible() {
            self.painted.set(false);
            return;
        }
        let mut complete = true;
        for (i, item) in self.shapes.iter().enumerate() {
            match item {
                Draw::Fill(r, c) => win.paint_quad(gpui::fill(r.bounds(self.z), rgb(*c))),
                Draw::FillRgba(r, c) => win.paint_quad(gpui::fill(r.bounds(self.z), *c)),
                Draw::BoxQuad {
                    rect,
                    bg,
                    border,
                    radius,
                } => {
                    let b_w = if border.is_some() { px(1.) } else { px(0.) };
                    let b_c = border.map_or_else(gpui::transparent_black, Into::into);
                    let f_c = bg.map_or_else(gpui::transparent_black, Into::into);
                    win.paint_quad(gpui::quad(
                        rect.bounds(self.z),
                        px(*radius * self.z),
                        f_c,
                        b_w,
                        b_c,
                        BorderStyle::Solid,
                    ));
                }
                Draw::Hatch(r, bg, stripe) => {
                    let bounds = r.bounds(self.z);
                    win.paint_quad(gpui::fill(bounds, rgb(*bg)));
                    let stripe_rgba = rgba_alpha(*stripe, 0.72);
                    let step = 5.5 * self.z;
                    let bh = f32::from(bounds.size.height);
                    let bw = f32::from(bounds.size.width);
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let mut pb = PathBuilder::stroke(px(1.4 * self.z));
                    let mut d = -bh;
                    while d < bw + bh {
                        pb.move_to(point(px(ox + d), px(oy + bh)));
                        pb.line_to(point(px(ox + d + bh), px(oy)));
                        d += step;
                    }
                    if let Ok(path) = pb.build() {
                        win.with_content_mask(Some(gpui::ContentMask { bounds }), |win| {
                            win.paint_path(path, stripe_rgba);
                        });
                    }
                }
                Draw::Rule(r) => {
                    let mut b = r.bounds(self.z);
                    let pixel = px(1. / win.scale_factor());
                    if r.2 == 0. {
                        b.size.width = pixel
                    } else {
                        b.size.height = pixel
                    }
                    win.paint_quad(gpui::fill(b, rgb(T::BORDER)))
                }
                Draw::Line(r, c) => {
                    let mut b = r.bounds(self.z);
                    b.size.height = px(1. / win.scale_factor());
                    win.paint_quad(gpui::fill(b, rgb(*c)));
                }
                Draw::Text(l) => {
                    if !self.paint_label(l, family, win, cx) && self.review_labels.contains(&i) {
                        complete = false;
                    }
                }
                Draw::FillPath(p, c) => win.paint_path(p.clone(), *c),
                Draw::Trace(p, c) => win.paint_path(p.clone(), rgb(*c)),
            }
        }
        self.painted.set(complete && win.is_visible());
        let Some((i, idx)) = hover else { return };
        let (x, y, label) = if let Some(hit) = self.hits.get(i) {
            win.paint_quad(gpui::fill(hit.rect.bounds(self.z), gpui::rgba(0xa6c9ff18)));
            if (self.review.is_some()
                && !matches!(hit.action, Action::Process(..) | Action::Select(_)))
                || hit.hint.chars().count() as f32 * self.cw < hit.rect.2 - 8.
            {
                return;
            }
            (hit.rect.0 + 4., hit.rect.1, hit.hint.clone())
        } else if let Some(p) = self.plots.get(i - self.hits.len()) {
            let x = p.rect.0 + p.rect.2 * sample_fraction(idx, p.count);
            win.paint_quad(gpui::fill(
                Box2(x, p.rect.1, 1., p.rect.3).bounds(self.z),
                rgba_alpha(T::FG_DIM, 0.7),
            ));
            let s = p.readout(idx);
            (x + 8., p.rect.1 + 26., s)
        } else {
            return;
        };
        let width = (label.chars().count() as f32 * self.cw + 18.).min(self.w);
        let left = x.min(self.w - width).max(0.);
        let top = if y < 26. { y + 24. } else { y - 24. };
        win.paint_quad(gpui::quad(
            Box2(left, top, width, 23.).bounds(self.z),
            px(3. * self.z),
            rgb(T::BG_ELEV),
            px(1.),
            rgb(Color::Rgb(0x3b, 0x44, 0x56)),
            BorderStyle::Solid,
        ));
        self.paint_label(
            &Label {
                rect: Box2(left + 7., top + 2., width - 9., 18.),
                text: label.into(),
                color: T::FG,
                bold: false,
                align: TextAlign::Left,
                size: 13.,
                shaped: OnceCell::new(),
            },
            family,
            win,
            cx,
        );
    }
}
fn sample_fraction(i: usize, count: usize) -> f32 {
    if count < 2 {
        1.
    } else {
        i as f32 / (count - 1) as f32
    }
}

#[cfg(test)]
#[path = "replay.rs"]
mod tests;
