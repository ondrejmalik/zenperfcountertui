//! Pixel layout shared by the GPUI painter and deterministic replay tests.
//! Coordinates are logical pixels at the default font scale.
use super::*;
use gpui::{point, px, size, Bounds, PathBuilder, Pixels, SharedString, TextRun, Window};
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
    shaped: OnceCell<gpui::ShapedLine>,
}
enum Draw {
    Fill(Box2, Color),
    Hatch(Box2, Color, Color),
    Rule(Box2),
    Text(Box<Label>),
    Trace(gpui::Path, Color),
}

pub(super) struct Series<'a>(pub &'static str, pub Option<&'a RingBuffer>, pub Color);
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
pub(super) fn shape(
    text: SharedString,
    color: Color,
    bold: bool,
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
        .shape_line(text, px(13. * z), &[run], None)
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
            shapes: Vec::with_capacity(150),
            hits: Vec::with_capacity(50),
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
    pub fn hatch(&mut self, r: Box2, bg: Color, stripe: Color) {
        if r.2 > 0. && r.3 > 0. {
            self.shapes.push(Draw::Hatch(r, bg, stripe))
        }
    }
    pub fn rule(&mut self, y: f32) {
        self.shapes.push(Draw::Rule(Box2(0., y, self.w, 0.)))
    }
    pub fn divider(&mut self, x: f32, y: f32, h: f32) {
        self.shapes.push(Draw::Rule(Box2(x, y, 0., h)))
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
        if w <= 0. {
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
            rect: Box2(x, y, w, 18.),
            text: text.into(),
            color: c,
            bold,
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
    pub fn buttons(&mut self, x: f32, y: f32, items: &[(char, &str)]) {
        let mut left = x;
        for &(k, label) in items {
            let width = label.chars().count() as f32 * self.cw + 17.;
            self.button(left, y, width, label, T::CYAN, key(k));
            left += width;
        }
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
        let Box2(x, y, w, h) = area;
        if h < 52. || w < 60. {
            return;
        }
        let mut max = floor.max(baseline.unwrap_or(0.));
        let mut count = 0;
        let mut lines = Vec::new();

        for Series(name, history, _) in series {
            let vals: Vec<_> = history.map_or_else(Vec::new, |r| r.iter().collect());
            for v in vals.iter().flatten() {
                max = max.max(*v);
            }
            count = count.max(vals.len());

            lines.push((*name, vals));
        }
        max = max.max(0.001);
        let avg = series.first().and_then(|s| s.1).and_then(RingBuffer::mean);
        let title_width = (title.chars().count() as f32 * self.cw + 20.).min(w * 0.55);
        self.text(x + 10., y + 3., title_width - 10., title, T::FG_BRIGHT);
        // Tie each live number to its trace. Keep the optional references
        // whole when the pane is narrow.
        let mut cursor = x + title_width;
        let mut legend = |label: String, color, optional: bool| {
            let width = label.chars().count() as f32 * self.cw + 3.;
            let remaining = x + w - 5. - cursor;
            if !optional || width <= remaining {
                self.text(cursor, y + 3., remaining.min(width), label, color);
                cursor += width + 10.;
            }
        };
        for ((name, vs), s) in lines.iter().zip(series) {
            legend(
                format!("{name} {}", value(vs.last().copied().flatten())),
                s.2,
                false,
            );
        }
        if let Some(b) = baseline {
            legend(format!("base {b:.2}"), T::BLUE, true);
        }
        if let Some(a) = avg {
            legend(format!("avg {a:.2}"), T::FG_DIM, true);
        }
        let r = Box2(x + 60., y + 30., w - 74., h - 44.);
        if r.2 < 2. {
            return;
        }
        let ypos = |v: f64| r.1 + r.3 * (1. - (v / max).clamp(0., 1.) as f32);
        for f in [0., 0.5, 1.] {
            if r.3 < 38. && f == 0.5 || r.3 < 19. && f == 0. {
                continue;
            }
            let yy = ypos(max * f);
            self.text(x + 9., yy - 9., 50., format!("{:.2}", max * f), T::FG_DIM);
            self.fill(Box2(r.0, yy, r.2, 0.65), T::BORDER);
        }
        if let Some(v) = avg {
            self.fill(Box2(r.0, ypos(v), r.2, 0.85), T::FG_MUTED)
        }
        if let Some(v) = baseline {
            for i in (0..r.2 as usize).step_by(10) {
                self.fill(Box2(r.0 + i as f32, ypos(v), 5., 1.), T::BLUE)
            }
        }
        for ((_, vals), s) in lines.iter().zip(series) {
            let mut path = PathBuilder::stroke(px(1.5 * self.z));
            let mut has_lines = false;
            for (i, v) in vals.iter().enumerate() {
                let Some(v) = v else { continue };
                let x = r.0 + r.2 * sample_fraction(i + count - vals.len(), count);
                let y = ypos(*v);
                let p = point(px(x * self.z), px(y * self.z));
                if i > 0 && vals[i - 1].is_some() {
                    path.line_to(p);
                    has_lines = true;
                } else if vals.get(i + 1).is_some_and(Option::is_some) {
                    path.move_to(p)
                } else {
                    self.fill(Box2(x - 1.5, y - 1.5, 3., 3.), s.2);
                }
            }
            if has_lines {
                if let Ok(p) = path.build() {
                    self.shapes.push(Draw::Trace(p, s.2))
                }
            }
        }
        if !lines.iter().any(|(_, vs)| vs.iter().any(Option::is_some)) {
            self.text(
                r.0 + 8.,
                r.1 + r.3 * 0.5 - 20.,
                r.2,
                "Waiting for measurements",
                T::FG_DIM,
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
        let line = l
            .shaped
            .get_or_init(|| shape(l.text.clone(), l.color, l.bold, family, self.z, win));
        let bounds = l.rect.bounds(self.z);
        let fits = line.width <= bounds.size.width + px(0.5);
        let mask = (!fits).then_some(gpui::ContentMask { bounds });
        let painted = win
            .with_content_mask(mask, |win| {
                line.paint(
                    bounds.origin,
                    bounds.size.height,
                    gpui::TextAlign::Left,
                    None,
                    win,
                    cx,
                )
            })
            .is_ok();
        fits && painted
            && l.rect.0 >= 0.
            && l.rect.0 + f32::from(line.width) / self.z <= self.w
            && l.rect.1 >= 0.
            && l.rect.1 + 18. <= self.h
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
                Draw::Hatch(r, bg, stripe) => {
                    win.paint_quad(gpui::fill(r.bounds(self.z), rgb(*bg)));
                    let stripe_rgb = rgb(*stripe);
                    let mut x = r.0;
                    while x < r.0 + r.2 {
                        let w = (r.0 + r.2 - x).min(2.);
                        win.paint_quad(gpui::fill(Box2(x, r.1, w, r.3).bounds(self.z), stripe_rgb));
                        x += 5.;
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
                Draw::Text(l) => {
                    if !self.paint_label(l, family, win, cx) && self.review_labels.contains(&i) {
                        complete = false;
                    }
                }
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
                rgb(T::FG),
            ));
            let s = p.readout(idx);
            (x + 8., p.rect.1 + 26., s)
        } else {
            return;
        };
        let width = (label.chars().count() as f32 * self.cw + 18.).min(self.w);
        let left = x.min(self.w - width).max(0.);
        let top = if y < 26. { y + 24. } else { y - 24. };
        win.paint_quad(gpui::fill(
            Box2(left, top, width, 23.).bounds(self.z),
            rgb(T::BG_SELECT),
        ));
        self.paint_label(
            &Label {
                rect: Box2(left + 7., top + 2., width - 9., 18.),
                text: label.into(),
                color: T::FG,
                bold: false,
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
