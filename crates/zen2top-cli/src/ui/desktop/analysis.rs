use super::*;
use tab_cache as tc;
use tab_profiler::{self as prof, ProfilerDomain, ProfilerFocus, ProfilerLayout};

fn fmt_mpki(v: Option<f64>) -> String {
    v.filter(|x| x.is_finite() && *x >= 0.0)
        .map_or_else(|| "N/A".into(), |x| format!("{x:.2}"))
}

fn fmt_pct(v: Option<f64>) -> String {
    v.filter(|x| x.is_finite() && *x >= 0.0)
        .map_or_else(|| "N/A".into(), |x| format!("{x:.1}%"))
}

fn fmt_rate_opt(v: Option<f64>) -> String {
    v.filter(|x| x.is_finite() && *x >= 0.0)
        .map_or_else(|| "N/A".into(), chrome::format_rate)
}

fn delta_text(live: Option<f64>, base: Option<f64>) -> Option<(String, Color)> {
    let (Some(l), Some(b)) = (
        live.filter(|v| v.is_finite() && *v >= 0.0),
        base.filter(|v| v.is_finite() && *v >= 0.0),
    ) else {
        return None;
    };
    let diff = l - b;
    if !diff.is_finite() {
        return None;
    }
    if diff.abs() < 0.005 {
        Some(("(0.00)".into(), T::FG_DIM))
    } else if diff > 0.0 {
        Some((format!("(+{diff:.2})"), T::RED))
    } else {
        Some((format!("({diff:.2})"), T::GREEN))
    }
}

impl Scene {
    fn cache_split_bar(
        &mut self,
        bar: Box2,
        first: (Option<f64>, Color, bool),
        second: (Option<f64>, Color, bool),
    ) {
        self.fill(bar, tc::TRACK_BG);
        let a = first.0.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);
        let b = second
            .0
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let total = a + b;
        if total <= 0.0 {
            self.outline_box(bar, Color::Rgb(0x22, 0x27, 0x32), 2.);
            return;
        }
        let mut first_w = bar.2 * (a / total) as f32;
        if a > 0.0 && b > 0.0 && bar.2 >= 4.0 {
            first_w = first_w.clamp(2.0, bar.2 - 2.0);
        }
        let second_w = (bar.2 - first_w).max(0.0);
        if first_w > 0.0 {
            let r = Box2(bar.0, bar.1, first_w, bar.3);
            if first.2 {
                self.hatch(r, tc::HWPF_HATCH_BG, first.1);
            } else {
                self.fill(r, first.1);
            }
        }
        if second_w > 0.0 {
            let r = Box2(bar.0 + first_w, bar.1, second_w, bar.3);
            if second.2 {
                self.hatch(r, tc::HWPF_HATCH_BG, second.1);
            } else {
                self.fill(r, second.1);
            }
        }
    }

    fn cache_single_bar(&mut self, bar: Box2, pct: Option<f64>, color: Color, hatched: bool) {
        self.fill(bar, tc::TRACK_BG);
        let Some(p) = pct.filter(|v| v.is_finite() && *v >= 0.0) else {
            self.outline_box(bar, Color::Rgb(0x22, 0x27, 0x32), 2.);
            return;
        };
        let fill_w =
            (bar.2 * (p / 100.0).clamp(0.0, 1.0) as f32).max(if p > 0.0 { 2.0 } else { 0.0 });
        if fill_w > 0.0 {
            let r = Box2(bar.0, bar.1, fill_w.min(bar.2), bar.3);
            if hatched {
                self.hatch(r, tc::HWPF_HATCH_BG, color);
            } else {
                self.fill(r, color);
            }
        }
    }

    fn cache_card_frame(
        &mut self,
        r: Box2,
        bg: Color,
        border: Color,
        title: &str,
        title_color: Color,
        right_label: Option<(&str, Color)>,
    ) {
        self.panel(r, bg, border, 3.);
        self.text_styled(r.0 + 10., r.1 + 5., r.2 - 110., title, title_color, true);
        if let Some((rl, rc)) = right_label {
            let rw = (rl.chars().count() as f32 * self.cw + 8.).min(r.2 * 0.45);
            self.text_right(r.0 + r.2 - rw - 8., r.1 + 5., rw, rl, rc, true);
        }
        self.h_line(r.0 + 1., r.1 + 24., r.2 - 2., border);
    }

    pub(super) fn cache(&mut self, a: &App, mut y: f32, end: f32) {
        if a.no_pmu || a.pack_plan.is_none() || a.snapshot.pmu_unavailable_reason.is_some() {
            self.button(
                8.,
                y + 10.,
                self.w - 16.,
                "Cache counters inactive    -    M  Select metric packs",
                T::FG_DIM,
                key('m'),
            );
            return;
        }
        let base = tc::active_baseline_rates(a);
        let d = tc::CacheFlowData::from_app(a, base.as_ref());
        let w = self.w;
        let cw = self.cw;

        // 1. Top stage flow header & Demand / HWPF legend strip.
        let mut hx = 12.;
        let segs: &[(&str, Color, bool)] = &[
            ("L1 --> L2 (Core Private)", T::FG_BRIGHT, true),
            ("  -->  ", T::FG_MUTED, false),
            ("L3 (Unified CCX · 16M)", tc::FETCH_AMBER, true),
            ("  -->  ", T::FG_MUTED, false),
            ("DRAM (Off-Chip)", tc::DATA_ROSE, true),
        ];
        for &(txt, col, bold) in segs {
            let sw = txt.chars().count() as f32 * cw;
            if hx + sw <= w - 12. {
                self.text_styled(hx, y + 4., sw + 4., txt, col, bold);
            }
            hx += sw;
        }

        // Right-aligned legend.
        let mut rx = w - 12.;
        let hwpf_note = "(prefetched)";
        let hw_nw = hwpf_note.chars().count() as f32 * cw;
        let hw_lbl = "HWPF ";
        let hw_lw = hw_lbl.chars().count() as f32 * cw;
        let dem_note = "(stalled)  ";
        let dem_nw = dem_note.chars().count() as f32 * cw;
        let dem_lbl = "Demand ";
        let dem_lw = dem_lbl.chars().count() as f32 * cw;
        let legend_full_w =
            hw_nw + hw_lw + 16. + dem_nw + dem_lw + 16. + if d.show_cpi { 56. } else { 0. };
        if rx - legend_full_w > hx + 12. {
            rx -= hw_nw;
            self.text(rx, y + 4., hw_nw + 4., hwpf_note, T::FG_DIM);
            rx -= hw_lw;
            self.text_styled(rx, y + 4., hw_lw + 4., hw_lbl, tc::HWPF_SKY, true);
            rx -= 14.;
            self.hatch(Box2(rx, y + 7., 10., 10.), tc::HWPF_HATCH_BG, tc::HWPF_SKY);
            rx -= dem_nw + 4.;
            self.text(rx, y + 4., dem_nw + 4., dem_note, T::FG_DIM);
            rx -= dem_lw;
            self.text_styled(rx, y + 4., dem_lw + 4., dem_lbl, T::FG_BRIGHT, true);
            rx -= 14.;
            self.fill(Box2(rx, y + 7., 10., 10.), tc::DATA_ROSE);
            if d.show_cpi {
                rx -= 62.;
                self.badge(
                    rx,
                    y + 4.,
                    "+CPI",
                    tc::FETCH_AMBER,
                    Color::Rgb(0x2c, 0x24, 0x12),
                );
            }
        }
        y += 26.;

        // 2. Three-column hardware flowchart (42% / 32% / 26%).
        let pad = 10.;
        let gap = 10.;
        let avail_h = (end - y).max(0.);
        let flow_h = (avail_h * 0.56)
            .clamp(216., 336.)
            .min((avail_h - 60.).max(180.));
        let inner_w = (w - pad * 2. - gap * 2.).max(120.);
        let col1_w = (inner_w * 0.42).floor();
        let col2_w = (inner_w * 0.32).floor();
        let col3_w = (inner_w - col1_w - col2_w).max(60.);
        let col1_x = pad;
        let col2_x = col1_x + col1_w + gap;
        let col3_x = col2_x + col2_w + gap;

        // Column 1: L1 -> L2 Core Private stacked cards.
        let mut cards = Vec::new();
        if d.has_l1l2_ic {
            cards.push((1u8, 1.0f32));
        }
        if d.has_l1l2_dc {
            cards.push((2u8, 1.0f32));
        }
        if d.has_l2_hwpf {
            cards.push((3u8, 0.56f32));
        }
        if cards.is_empty() {
            let card = Box2(col1_x, y, col1_w, flow_h);
            self.cache_card_frame(
                card,
                tc::CARD_BG,
                tc::CARD_BORDER,
                "L1 -> L2 · Core Private",
                T::FG_DIM,
                None,
            );
            self.text(
                card.0 + 12.,
                card.1 + 36.,
                card.2 - 24.,
                "L1/L2 packs inactive (press M)",
                T::FG_DIM,
            );
        } else {
            let cgap = 8.;
            let total_weight: f32 = cards.iter().map(|c| c.1).sum();
            let usable_h = (flow_h - cgap * (cards.len() - 1) as f32).max(90.);
            let mut cy = y;
            for (kind, weight) in cards {
                let ch = (usable_h * (weight / total_weight)).floor();
                let r = Box2(col1_x, cy, col1_w, ch);
                match kind {
                    1 => self.cache_fetch_card(r, &d),
                    2 => self.cache_data_card(r, &d),
                    _ => self.cache_l2pf_card(r, &d),
                }
                cy += ch + cgap;
            }
        }

        // Column 2: L3 Unified CCX (16M).
        self.cache_l3_card(Box2(col2_x, y, col2_w, flow_h), &d);

        // Column 3: DRAM Off-Chip.
        self.cache_dram_card(Box2(col3_x, y, col3_w, flow_h), &d);

        // 3. Bottom Split-2 time-series plots: DRAM MPKI | L3 latency (ns).
        let plot_y = y + flow_h + 10.;
        if end - plot_y >= 56. {
            self.rule(plot_y - 2.);
            self.divider(w / 2., plot_y - 1., end - plot_y + 1.);
            let left_rect = Box2(0., plot_y, w / 2., end - plot_y);
            let right_rect = Box2(w / 2., plot_y, w / 2., end - plot_y);
            self.plot_with_bands(
                left_rect,
                "DRAM MPKI",
                &[Series("", Some(&a.history.dram_mpki), T::RED)],
                &[],
                PlotOptions {
                    baseline: base.as_ref().and_then(|b| b.dem_dram_mpki),
                    floor: 0.2,
                    unit_suffix: "",
                    axis_decimals: 2,
                    fixed_max: None,
                },
            );
            self.plot_with_bands(
                right_rect,
                "L3 latency",
                &[Series("ns", Some(&a.history.l3_lat_ns), T::CYAN)],
                &[],
                PlotOptions {
                    baseline: base
                        .as_ref()
                        .filter(|b| b.available.contains("l3_lat_ns"))
                        .map(|b| b.l3_lat_ns),
                    floor: 1.,
                    unit_suffix: " ns",
                    axis_decimals: 0,
                    fixed_max: None,
                },
            );
        }
    }

    fn cache_fetch_card(&mut self, r: Box2, d: &tc::CacheFlowData) {
        let cw = self.cw;
        let cpi_tag = d
            .cpi_fetch
            .filter(|_| d.show_cpi)
            .map(|c| format!("{c:.2}c"));
        self.cache_card_frame(
            r,
            tc::CARD_BG,
            tc::CARD_BORDER,
            "FETCH · I-Cache",
            tc::FETCH_AMBER,
            cpi_tag.as_deref().map(|s| (s, tc::FETCH_AMBER)),
        );
        let top = r.1 + 30.;
        let step = ((r.3 - 34.) / 3.0).clamp(18., 28.);

        // Row 1: L1i Miss --> mpki MPKI (+delta)   rate
        let l1_mpki = fmt_mpki(d.l1i_mpki);
        let mut rx = r.0 + 10.;
        self.text(rx, top, 9. * cw, "L1i Miss ", T::FG_DIM);
        rx += 9. * cw;
        self.text(rx, top, 4. * cw, "--> ", T::FG_MUTED);
        rx += 4. * cw;
        self.text_styled(
            rx,
            top,
            l1_mpki.len() as f32 * cw + 4.,
            &l1_mpki,
            T::FG_BRIGHT,
            true,
        );
        rx += l1_mpki.len() as f32 * cw + 5.;
        self.text(rx, top, 5. * cw, "MPKI", T::FG_DIM);
        rx += 5. * cw;
        if d.has_base {
            if let Some((dt, dc)) = delta_text(d.l1i_mpki, d.base_l1i) {
                self.text(rx, top, dt.len() as f32 * cw + 4., dt, dc);
            }
        }
        let rate_s = fmt_rate_opt(d.l1i_rate);
        self.text_right(r.0 + r.2 - 110., top, 100., rate_s, T::FG_DIM, false);

        // Row 2: |- L2i Hit pct% [bar] hit_mpki   in L2
        let y2 = top + step;
        let hit_s = format!("{:>5}", fmt_pct(d.l2i_hit_pct));
        let hit_m = fmt_mpki(d.l2i_hit_mpki);
        let prefix_w = 18. * cw;
        let right_lbl = "in L2";
        let right_w = right_lbl.len() as f32 * cw + 10.;
        let num_w = hit_m.len() as f32 * cw + 10.;
        let bar_x = r.0 + 10. + prefix_w;
        let bar_w = (r.0 + r.2 - 10. - right_w - num_w - bar_x).clamp(24., 160.);
        self.text(r.0 + 10., y2, 3. * cw, "|- ", T::FG_MUTED);
        self.text_styled(
            r.0 + 10. + 3. * cw,
            y2,
            8. * cw,
            "L2i Hit ",
            tc::FETCH_CYAN,
            true,
        );
        self.text_styled(
            r.0 + 10. + 11. * cw,
            y2,
            7. * cw,
            hit_s,
            tc::HIT_EMERALD,
            true,
        );
        self.cache_single_bar(
            Box2(bar_x, y2 + 4., bar_w, 10.),
            d.l2i_hit_pct,
            tc::FETCH_CYAN,
            false,
        );
        self.text(bar_x + bar_w + 8., y2, num_w, &hit_m, T::FG);
        self.text_right(
            r.0 + r.2 - right_w - 6.,
            y2,
            right_w,
            right_lbl,
            T::FG_MUTED,
            false,
        );

        // Row 3: |_ L2i->L3+ miss% ---- to_l3   -->
        let y3 = top + step * 2.;
        let miss_s = format!("{:>5}", fmt_pct(d.l2i_miss_pct));
        let to_l3 = fmt_mpki(d.l2i_to_l3);
        self.text(r.0 + 10., y3, 3. * cw, "|_ ", T::FG_MUTED);
        self.text_styled(
            r.0 + 10. + 3. * cw,
            y3,
            8. * cw,
            "L2i->L3+",
            tc::FETCH_AMBER,
            true,
        );
        self.text(r.0 + 10. + 11. * cw, y3, 7. * cw, miss_s, tc::FETCH_AMBER);
        self.h_line(bar_x, y3 + 9., bar_w, T::FG_MUTED);
        self.text_styled(bar_x + bar_w + 8., y3, num_w, &to_l3, tc::FETCH_AMBER, true);
        self.text_right(
            r.0 + r.2 - right_w - 6.,
            y3,
            right_w,
            "-->",
            tc::FETCH_AMBER,
            true,
        );

        self.hit(
            r,
            Action::Copy,
            format!(
                "FETCH I-Cache  L1i miss {l1_mpki} MPKI  L2i hit {}  ->L3+ {to_l3}",
                fmt_pct(d.l2i_hit_pct)
            ),
        );
    }

    fn cache_data_card(&mut self, r: Box2, d: &tc::CacheFlowData) {
        let cw = self.cw;
        let cpi_tag = d
            .cpi_data
            .filter(|_| d.show_cpi)
            .map(|c| format!("{c:.2}c"));
        self.cache_card_frame(
            r,
            tc::CARD_BG,
            tc::CARD_BORDER,
            "DATA · D-Cache",
            tc::DATA_ROSE,
            cpi_tag.as_deref().map(|s| (s, tc::DATA_ROSE)),
        );
        let top = r.1 + 30.;
        let step = ((r.3 - 34.) / 3.0).clamp(18., 28.);

        // Row 1: L1d Hit pct% -> mpki MPKI (+delta)   rate
        let l1_hit = fmt_pct(d.l1d_hit_pct);
        let l1_mpki = fmt_mpki(d.l1d_mpki);
        let mut rx = r.0 + 10.;
        self.text(rx, top, 8. * cw, "L1d Hit ", T::FG_DIM);
        rx += 8. * cw;
        self.text_styled(
            rx,
            top,
            l1_hit.len() as f32 * cw + 4.,
            &l1_hit,
            tc::HIT_EMERALD,
            true,
        );
        rx += l1_hit.len() as f32 * cw + 5.;
        self.text(rx, top, 3.5 * cw, "-> ", T::FG_MUTED);
        rx += 3.5 * cw;
        self.text_styled(
            rx,
            top,
            l1_mpki.len() as f32 * cw + 4.,
            &l1_mpki,
            T::FG_BRIGHT,
            true,
        );
        rx += l1_mpki.len() as f32 * cw + 5.;
        self.text(rx, top, 5. * cw, "MPKI", T::FG_DIM);
        rx += 5. * cw;
        if d.has_base {
            if let Some((dt, dc)) = delta_text(d.l1d_mpki, d.base_l1d) {
                self.text(rx, top, dt.len() as f32 * cw + 4., dt, dc);
            }
        }
        self.text_right(
            r.0 + r.2 - 110.,
            top,
            100.,
            fmt_rate_opt(d.l1d_rate),
            T::FG_DIM,
            false,
        );

        // Row 2: |- L2d Hit pct% [bar] hit_mpki   in L2
        let y2 = top + step;
        let hit_s = format!("{:>5}", fmt_pct(d.l2d_hit_pct));
        let hit_m = fmt_mpki(d.l2d_hit_mpki);
        let prefix_w = 18. * cw;
        let right_lbl = "in L2";
        let right_w = right_lbl.len() as f32 * cw + 10.;
        let num_w = hit_m.len() as f32 * cw + 10.;
        let bar_x = r.0 + 10. + prefix_w;
        let bar_w = (r.0 + r.2 - 10. - right_w - num_w - bar_x).clamp(24., 160.);
        self.text(r.0 + 10., y2, 3. * cw, "|- ", T::FG_MUTED);
        self.text_styled(
            r.0 + 10. + 3. * cw,
            y2,
            8. * cw,
            "L2d Hit ",
            tc::DATA_PEACH,
            true,
        );
        self.text_styled(
            r.0 + 10. + 11. * cw,
            y2,
            7. * cw,
            hit_s,
            tc::HIT_EMERALD,
            true,
        );
        self.cache_single_bar(
            Box2(bar_x, y2 + 4., bar_w, 10.),
            d.l2d_hit_pct,
            tc::DATA_PEACH,
            false,
        );
        self.text(bar_x + bar_w + 8., y2, num_w, &hit_m, T::FG);
        self.text_right(
            r.0 + r.2 - right_w - 6.,
            y2,
            right_w,
            right_lbl,
            T::FG_MUTED,
            false,
        );

        // Row 3: |_ L2d->L3 miss% ---- to_l3   -->
        let y3 = top + step * 2.;
        let miss_s = format!("{:>5}", fmt_pct(d.l2d_miss_pct));
        let to_l3 = fmt_mpki(d.l2d_to_l3);
        self.text(r.0 + 10., y3, 3. * cw, "|_ ", T::FG_MUTED);
        self.text_styled(
            r.0 + 10. + 3. * cw,
            y3,
            8. * cw,
            "L2d->L3 ",
            tc::DATA_ORANGE,
            true,
        );
        self.text(r.0 + 10. + 11. * cw, y3, 7. * cw, miss_s, tc::DATA_PEACH);
        self.h_line(bar_x, y3 + 9., bar_w, T::FG_MUTED);
        self.text_styled(bar_x + bar_w + 8., y3, num_w, &to_l3, tc::DATA_ORANGE, true);
        self.text_right(
            r.0 + r.2 - right_w - 6.,
            y3,
            right_w,
            "-->",
            tc::DATA_ORANGE,
            true,
        );

        self.hit(
            r,
            Action::Copy,
            format!(
                "DATA D-Cache  L1d hit {l1_hit}  miss {l1_mpki} MPKI  L2d hit {}  ->L3 {to_l3}",
                fmt_pct(d.l2d_hit_pct)
            ),
        );
    }

    fn cache_l2pf_card(&mut self, r: Box2, d: &tc::CacheFlowData) {
        let cw = self.cw;
        self.cache_card_frame(
            r,
            tc::HWPF_BG,
            tc::HWPF_BORDER,
            "L2 HWPF Streamer",
            tc::HWPF_SKY,
            Some(("Prefetch-only", T::FG_DIM)),
        );
        let y = r.1 + 29. + ((r.3 - 50.).max(0.) * 0.3);
        let mpki = fmt_mpki(d.l2pf_tot_mpki);
        let rate_s = fmt_rate_opt(d.l2pf_tot_rate);
        let hit_s = fmt_pct(d.l2pf_l3_hit_pct);
        let mut lx = r.0 + 10.;
        self.text(lx, y, 7. * cw, "Issued ", T::FG_DIM);
        lx += 7. * cw;
        self.text_styled(
            lx,
            y,
            mpki.len() as f32 * cw + 4.,
            &mpki,
            tc::HWPF_SKY,
            true,
        );
        lx += mpki.len() as f32 * cw + 5.;
        let tail = format!("MPKI ({rate_s})");
        self.text(lx, y, (r.0 + r.2 * 0.62 - lx).max(0.), &tail, T::FG_DIM);
        let right = format!("L3 Hit {hit_s} -->");
        let rw = right.chars().count() as f32 * cw + 8.;
        self.text_styled(r.0 + r.2 - rw - 6., y, rw, "L3 Hit ", T::FG_DIM, false);
        let hit_x = r.0 + r.2 - (hit_s.len() + 4) as f32 * cw - 10.;
        self.text_styled(
            hit_x,
            y,
            (hit_s.len() + 1) as f32 * cw + 4.,
            &hit_s,
            tc::HIT_EMERALD,
            true,
        );
        self.text_styled(r.0 + r.2 - 34., y, 30., "-->", tc::HWPF_SKY, true);
        self.hit(
            r,
            Action::Copy,
            format!("L2 HWPF Streamer  Issued {mpki} MPKI ({rate_s})  L3 Hit {hit_s}"),
        );
    }

    fn cache_l3_card(&mut self, r: Box2, d: &tc::CacheFlowData) {
        let cw = self.cw;
        self.cache_card_frame(
            r,
            tc::CARD_BG,
            tc::CARD_BORDER,
            if r.2 >= 260. {
                "L3 · Unified CCX (16M)"
            } else {
                "L3 · Unified CCX"
            },
            tc::FETCH_AMBER,
            Some(("0-Mux Free", T::FG_DIM)),
        );
        let bar_w = (r.2 - 20.).max(20.);
        let mut cy = r.1 + 31.;

        // Band 1: Unified CCX L3.
        self.text(r.0 + 10., cy, 7. * cw, "Access ", T::FG_DIM);
        let acc = fmt_rate_opt(d.l3_acc_rate);
        self.text_styled(r.0 + 10. + 7. * cw, cy, 100., &acc, T::FG_BRIGHT, true);
        let hit_s = fmt_pct(d.l3_hit_pct);
        self.text_right(
            r.0 + r.2 - 120.,
            cy,
            110.,
            format!("Hit {hit_s}"),
            tc::HIT_EMERALD,
            true,
        );
        cy += 21.;
        self.cache_split_bar(
            Box2(r.0 + 10., cy, bar_w, 14.),
            (d.l3_hit_pct, tc::FETCH_AMBER, false),
            (d.l3_miss_pct, tc::DATA_ROSE, false),
        );
        cy += 18.;
        self.text(r.0 + 10., cy, r.2 * 0.55, "I+D+HWPF unified", T::FG_DIM);
        let miss_s = format!("{} miss -->", fmt_pct(d.l3_miss_pct));
        self.text_right(r.0 + r.2 - 130., cy, 120., miss_s, tc::DATA_ROSE, true);
        cy += 24.;

        // Band 2: DC -> L3 Hit (Demand vs HWPF).
        if d.has_dc_fills() {
            self.h_line(r.0 + 1., cy - 4., r.2 - 2., tc::CARD_BORDER);
            cy += 2.;
            self.text_styled(r.0 + 10., cy, 110., "DC -> L3 Hit", tc::DATA_ORANGE, true);
            let tot = format!("{}  {}", fmt_mpki(d.dc_l3_tot), fmt_rate_opt(d.dc_l3_rate));
            self.text_right(r.0 + r.2 - 160., cy, 150., &tot, T::FG_BRIGHT, false);
            cy += 21.;
            self.cache_split_bar(
                Box2(r.0 + 10., cy, bar_w, 14.),
                (d.dc_l3_dem, tc::DATA_ORANGE, false),
                (d.dc_l3_pf.filter(|_| d.has_dc_hwpf), tc::HWPF_SKY, true),
            );
            cy += 18.;
            let dem_str = fmt_mpki(d.dc_l3_dem);
            let pf_str = fmt_mpki(d.dc_l3_pf);
            let mut lx = r.0 + 10.;
            if d.has_dc_dem {
                self.text_styled(
                    lx,
                    cy,
                    dem_str.len() as f32 * cw + 4.,
                    &dem_str,
                    tc::DATA_PEACH,
                    true,
                );
                lx += dem_str.len() as f32 * cw + 3.;
                self.text(lx, cy, 4. * cw, "Dem", T::FG_DIM);
                lx += 4. * cw;
            }
            if d.has_dc_dem && d.has_dc_hwpf {
                self.text(lx, cy, 2.5 * cw, "+ ", T::FG_MUTED);
                lx += 2.5 * cw;
            }
            if d.has_dc_hwpf {
                self.text_styled(
                    lx,
                    cy,
                    pf_str.len() as f32 * cw + 4.,
                    &pf_str,
                    tc::HWPF_SKY,
                    true,
                );
                lx += pf_str.len() as f32 * cw + 3.;
                self.text(lx, cy, 3. * cw, "PF", T::FG_DIM);
            }
            let right_s = if d.has_dc_dem {
                d.dc_l3_share_pct
                    .map_or("N/A".into(), |p| format!("{p:.1}% DC"))
            } else {
                "HWPF only".into()
            };
            self.text_right(
                r.0 + r.2 - 110.,
                cy,
                100.,
                right_s,
                if d.has_dc_dem {
                    tc::HIT_EMERALD
                } else {
                    tc::HWPF_SKY
                },
                true,
            );
            cy += 20.;
            if (d.show_cpi && d.cpi_dc_l3_dem.is_some()) || d.has_base {
                if let Some(c) = d.cpi_dc_l3_dem.filter(|_| d.show_cpi) {
                    self.text(
                        r.0 + 10.,
                        cy,
                        130.,
                        format!("Dem stall: {c:.2}c"),
                        tc::DATA_ORANGE,
                    );
                }
                if d.has_base {
                    if let Some((dt, dc)) = delta_text(d.dc_l3_tot, d.base_dc_l3) {
                        self.text_right(r.0 + r.2 - 90., cy, 80., dt, dc, false);
                    }
                }
                cy += 18.;
            }
        }

        // Band 3: L2 HWPF -> L3 Hit.
        if d.has_l2_hwpf && cy + 40. <= r.1 + r.3 {
            self.h_line(r.0 + 1., cy - 2., r.2 - 2., tc::CARD_BORDER);
            cy += 4.;
            self.text_styled(r.0 + 10., cy, 120., "L2 HWPF -> L3", tc::HWPF_SKY, true);
            let right_s = format!(
                "{}  {}",
                fmt_mpki(d.l2pf_l3_mpki),
                fmt_rate_opt(d.l2pf_l3_rate)
            );
            self.text_right(r.0 + r.2 - 150., cy, 140., right_s, tc::HWPF_SKY, false);
            cy += 21.;
            let hit_lbl = format!("{} hit", fmt_pct(d.l2pf_l3_hit_pct));
            let lw = hit_lbl.len() as f32 * cw + 12.;
            self.cache_single_bar(
                Box2(r.0 + 10., cy + 2., (bar_w - lw).max(20.), 12.),
                d.l2pf_l3_hit_pct,
                tc::HWPF_SKY,
                true,
            );
            self.text_right(
                r.0 + r.2 - lw - 4.,
                cy,
                lw - 6.,
                hit_lbl,
                tc::HIT_EMERALD,
                true,
            );
        }

        self.hit(
            r,
            Action::Copy,
            format!(
                "L3 Unified CCX  Access {acc}  Hit {hit_s}  DC->L3 {} MPKI",
                fmt_mpki(d.dc_l3_tot)
            ),
        );
    }

    fn cache_dram_card(&mut self, r: Box2, d: &tc::CacheFlowData) {
        let lat_pill = match (d.lat_ns, d.lat_cyc) {
            (Some(ns), _) => format!("{ns:.1}ns"),
            (None, Some(c)) => format!("{c:.0}c"),
            _ => "N/A".into(),
        };
        self.cache_card_frame(
            r,
            tc::DRAM_BG,
            tc::DRAM_BORDER,
            if r.2 >= 215. {
                "DRAM · Off-Chip"
            } else {
                "DRAM"
            },
            tc::DATA_ROSE,
            Some((&lat_pill, tc::FETCH_AMBER)),
        );
        let bar_w = (r.2 - 20.).max(20.);
        let mut cy = r.1 + 31.;

        // Band 1: Unified CCX Miss + Latency.
        self.text_styled(r.0 + 10., cy, 90., "CCX Miss", tc::DATA_ROSE, true);
        let miss_s = format!("{} MPKI", fmt_mpki(d.ccx_miss_mpki));
        self.text_right(r.0 + r.2 - 120., cy, 110., miss_s, tc::DATA_ROSE, true);
        cy += 21.;
        self.text(
            r.0 + 10.,
            cy,
            100.,
            fmt_rate_opt(d.ccx_miss_rate),
            T::FG_DIM,
        );
        let cyc_s = d.lat_cyc.map_or("N/A".into(), |c| format!("{c:.0} cyc"));
        self.text_right(r.0 + r.2 - 100., cy, 90., cyc_s, tc::FETCH_AMBER, true);
        cy += 20.;
        if d.has_base {
            if let Some((dt, dc)) = delta_text(d.ccx_miss_mpki, d.base_ccx_miss) {
                self.text_right(r.0 + r.2 - 90., cy, 80., dt, dc, false);
            }
        }
        cy += 18.;

        // Band 2: DC -> DRAM (Demand vs HWPF) with severity badge.
        if d.has_dc_fills() {
            self.h_line(r.0 + 1., cy - 4., r.2 - 2., tc::DRAM_DIVIDER);
            cy += 2.;
            self.text_styled(r.0 + 10., cy, 100., "DC -> DRAM", tc::DATA_ROSE, true);
            let tot = format!(
                "{}  {}",
                fmt_mpki(d.dc_dram_tot),
                fmt_rate_opt(d.dc_dram_rate)
            );
            self.text_right(r.0 + r.2 - 135., cy, 125., &tot, T::FG_BRIGHT, false);
            cy += 21.;
            self.cache_split_bar(
                Box2(r.0 + 10., cy, bar_w, 14.),
                (d.dc_dram_dem, tc::DATA_ROSE, false),
                (d.dc_dram_pf.filter(|_| d.has_dc_hwpf), tc::HWPF_SKY, true),
            );
            cy += 18.;
            let dem_s = fmt_mpki(d.dc_dram_dem);
            let pf_s = fmt_mpki(d.dc_dram_pf);
            let mut lx = r.0 + 10.;
            if d.has_dc_dem {
                self.text_styled(
                    lx,
                    cy,
                    dem_s.len() as f32 * self.cw + 4.,
                    &dem_s,
                    tc::DATA_ROSE,
                    true,
                );
                lx += dem_s.len() as f32 * self.cw + 1.;
                self.text(lx, cy, 14., "d", tc::BADGE_DEM_FG);
                lx += 11.;
            }
            if d.has_dc_dem && d.has_dc_hwpf {
                self.text(lx, cy, 10., "+", T::FG_MUTED);
                lx += 9.;
            }
            if d.has_dc_hwpf {
                self.text_styled(
                    lx,
                    cy,
                    pf_s.len() as f32 * self.cw + 4.,
                    &pf_s,
                    tc::HWPF_SKY,
                    true,
                );
                lx += pf_s.len() as f32 * self.cw + 1.;
                self.text(lx, cy, 20., "pf", T::FG_DIM);
            }
            let (b_txt, b_fg, b_bg) = match (d.has_dc_dem, d.has_dc_hwpf) {
                (true, true) => {
                    let dem_pct = d.dc_dram_dem_pct;
                    let txt = dem_pct.map_or("N/A".into(), |p| format!("{p:.0}% Dem"));
                    let rounded = dem_pct.map_or(0.0, f64::round);
                    let dem_mpki = d.dc_dram_dem.unwrap_or(0.0);
                    let (fg, bg) = if rounded >= 70.0 && dem_mpki >= 1.0 {
                        (tc::BADGE_CRIT_FG, tc::BADGE_CRIT_BG)
                    } else if rounded <= 20.0 && dem_pct.is_some() {
                        (tc::BADGE_PF_FG, tc::BADGE_PF_BG)
                    } else {
                        (tc::BADGE_DEM_FG, tc::BADGE_DEM_BG)
                    };
                    (txt, fg, bg)
                }
                (true, false) => ("Demand only".into(), tc::BADGE_DEM_FG, tc::BADGE_DEM_BG),
                (false, true) => ("HWPF only".into(), tc::BADGE_PF_FG, tc::BADGE_PF_BG),
                (false, false) => (String::new(), T::FG_DIM, tc::DRAM_BG),
            };
            if !b_txt.is_empty() {
                let bw = b_txt.chars().count() as f32 * (self.cw * 0.92) + 12.;
                self.badge(r.0 + r.2 - bw - 8., cy, &b_txt, b_fg, b_bg);
            }
            cy += 21.;
            if (d.show_cpi && d.cpi_dc_dram_dem.is_some()) || d.has_base {
                if let Some(c) = d.cpi_dc_dram_dem.filter(|_| d.show_cpi) {
                    self.text(
                        r.0 + 10.,
                        cy,
                        120.,
                        format!("Dem stall: {c:.2}c"),
                        tc::DATA_ROSE,
                    );
                }
                if d.has_base {
                    if let Some((dt, dc)) = delta_text(d.dc_dram_tot, d.base_dc_dram) {
                        self.text_right(r.0 + r.2 - 90., cy, 80., dt, dc, false);
                    }
                }
                cy += 18.;
            }
        }

        // Band 3: L2PF -> DRAM.
        if d.has_l2_hwpf && cy + 38. <= r.1 + r.3 {
            self.h_line(r.0 + 1., cy - 2., r.2 - 2., tc::DRAM_DIVIDER);
            cy += 4.;
            self.text_styled(r.0 + 10., cy, 90., "L2PF -> DR", tc::HWPF_SKY, true);
            let right_s = format!(
                "{}  {}",
                fmt_mpki(d.l2pf_dram_mpki),
                fmt_rate_opt(d.l2pf_dram_rate)
            );
            self.text_right(r.0 + r.2 - 135., cy, 125., right_s, tc::HWPF_SKY, false);
            cy += 20.;
            self.text(r.0 + 10., cy, 100., "Prefetch BW", T::FG_DIM);
            self.text_right(
                r.0 + r.2 - 100.,
                cy,
                90.,
                format!("{} DRAM", fmt_pct(d.l2pf_dram_pct)),
                tc::HWPF_SKY,
                true,
            );
        }

        self.hit(
            r,
            Action::Copy,
            format!(
                "DRAM Off-Chip  {lat_pill}  CCX miss {} MPKI  DC->DRAM {} MPKI",
                fmt_mpki(d.ccx_miss_mpki),
                fmt_mpki(d.dc_dram_tot)
            ),
        );
    }

    pub(super) fn tlb(&mut self, a: &App, mut y: f32, end: f32) {
        let enabled = [
            a.has_pack(MetricPack::ItlbFull),
            a.has_pack(MetricPack::DtlbFull),
        ];
        let h = ((end - y) * 0.36).min(300.);
        let w = self.w;
        if enabled == [false, false] {
            self.button(
                7.,
                y,
                w - 14.,
                "M   Enable iTLB or dTLB packs to plot page walks",
                T::YELLOW,
                key('m'),
            );
            y += 26.;
        } else {
            let width = if enabled == [true, true] {
                self.divider(w / 2., y, h);
                w / 2.
            } else {
                w
            };
            if enabled[0] {
                self.plot(
                    Box2(0., y, width, h),
                    "iTLB walks MPKI",
                    &[Series("", Some(&a.history.l2_itlb_mpki), T::CYAN)],
                    tab_tlb::baseline_value(a, "l2_itlb_mpki"),
                    0.2,
                );
            }
            if enabled[1] {
                self.plot(
                    Box2(w - width, y, width, h),
                    "dTLB walks MPKI",
                    &[Series("", Some(&a.history.l2_dtlb_mpki), T::ORANGE)],
                    tab_tlb::baseline_value(a, "l2_dtlb_mpki"),
                    0.2,
                );
            }
            y += h;
            let itlb = tab_tlb::itlb_metrics(a).1;
            let dtlb = tab_tlb::dtlb_metrics(a).1;
            self.text(12., y, 120., "iTLB L1 miss ", T::FG_DIM);
            self.text_styled(
                118.,
                y,
                90.,
                format!("{}%", value(itlb)),
                itlb.map_or(T::FG_DIM, |v| {
                    chrome::severity_style(v, 5.0, 15.0, false)
                        .fg
                        .unwrap_or(T::CYAN)
                }),
                true,
            );
            self.text(220., y, 220., "dTLB L1 misses hitting L2 ", T::FG_DIM);
            self.text_styled(
                432.,
                y,
                140.,
                format!("{} MPKI", value(dtlb)),
                dtlb.map_or(T::FG_DIM, |v| {
                    chrome::severity_style(v, 4.0, 12.0, false)
                        .fg
                        .unwrap_or(T::ORANGE)
                }),
                true,
            );
            y += 22.;
        }
        self.rule(y);
        y += 6.;
        let state = &a.ifeo;
        if let Some(error) = &state.error {
            self.text(12., y, w - 24., error, T::RED);
            y += 22.;
        }
        if state.loading {
            self.text(
                12.,
                y,
                w - 24.,
                "Reading module backing and registry settings...",
                T::FG_DIM,
            );
            return;
        }
        let Some(snapshot) = &state.snapshot else {
            self.button(
                7.,
                y,
                w - 14.,
                "P   Attach a process to inspect modules and large pages",
                T::CYAN,
                key('p'),
            );
            return;
        };
        let mut hx = 12.;
        let m_lbl = format!("IFEO master {:?}   ", snapshot.master);
        self.text_styled(
            hx,
            y,
            m_lbl.len() as f32 * self.cw + 4.,
            &m_lbl,
            T::FG_BRIGHT,
            true,
        );
        hx += m_lbl.len() as f32 * self.cw + 8.;
        let e_lbl = format!("Elevated {}   ", snapshot.elevated);
        self.text_styled(
            hx,
            y,
            e_lbl.len() as f32 * self.cw + 4.,
            &e_lbl,
            if snapshot.elevated {
                T::GREEN
            } else {
                T::YELLOW
            },
            false,
        );
        hx += e_lbl.len() as f32 * self.cw + 8.;
        let p_lbl = format!("Pending {}   Space Propose change", state.pending.len());
        let master_btn_w = 220.;
        let rem = (w - master_btn_w - hx - 16.).max(0.);
        if rem > 40. {
            self.text(
                hx,
                y,
                rem,
                p_lbl,
                if state.pending.is_empty() {
                    T::FG_DIM
                } else {
                    T::YELLOW
                },
            );
        }
        self.button(
            w - master_btn_w - 8.,
            y - 1.,
            master_btn_w,
            "Shift+U  Master setting",
            T::CYAN,
            key('U'),
        );
        y += 25.;
        self.text(
            12.,
            y,
            w - 20.,
            "Page     IFEO   Share    Prot    Size MiB    Observation     Module",
            T::FG_DIM,
        );
        y += 20.;
        let flag = |v: Option<bool>| match v {
            Some(true) => "Yes",
            Some(false) => "No",
            None => "N/A",
        };
        let sel = state.selected_index();
        let cw = self.cw;
        for (j, i) in self
            .range(y, end - y, snapshot.modules.len(), sel)
            .enumerate()
        {
            let m = &snapshot.modules[i];
            let top = y + j as f32 * 20.;
            let area = Box2(6., top, w - 24., 20.);
            let is_sel = sel == i;
            if is_sel {
                self.fill(area, T::BG_SELECT);
                self.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                self.selected.clone_from(&m.name);
            }
            let (backing, back_col, back_bold) = match m.large_page {
                Some(true) => ("2 MiB", T::GREEN, true),
                Some(false) => ("4 KiB", T::YELLOW, false),
                None => ("N/A", T::FG_DIM, false),
            };
            let ifeo_col = match m.configured {
                Some(true) => T::CYAN,
                Some(false) => T::FG_DIM,
                None => T::FG_MUTED,
            };
            let (obs, obs_col) = match m.observation {
                tab_tlb::ModuleObservation::Loaded(_) => ("Loaded", T::GREEN),
                tab_tlb::ModuleObservation::Unloaded => ("Unloaded", T::FG_DIM),
                _ => ("Unverified", T::YELLOW),
            };
            let mut cx = 12.;
            self.text_styled(cx, top + 1., 9. * cw, backing, back_col, back_bold);
            cx += 9. * cw;
            self.text(cx, top + 1., 7. * cw, flag(m.configured), ifeo_col);
            cx += 7. * cw;
            self.text(cx, top + 1., 9. * cw, flag(m.shared), T::FG);
            cx += 9. * cw;
            self.text(cx, top + 1., 8. * cw, m.prot.unwrap_or("N/A"), T::FG_DIM);
            cx += 8. * cw;
            self.text(
                cx,
                top + 1.,
                11. * cw,
                format!("{:>8.2}", m.size_bytes as f64 / 1048576.),
                T::FG,
            );
            cx += 13. * cw;
            self.text(cx, top + 1., 16. * cw, obs, obs_col);
            cx += 16. * cw;
            let name_txt = if m.protected {
                format!("{} ", m.name)
            } else {
                m.name.clone()
            };
            let nw = (name_txt.chars().count() as f32 * cw + 4.).min((w - cx - 24.).max(0.));
            self.text_styled(
                cx,
                top + 1.,
                nw,
                name_txt,
                if is_sel { T::FG_BRIGHT } else { T::FG },
                is_sel,
            );
            if m.protected {
                let px_pos = cx + nw;
                if px_pos + 12. * cw < w - 18. {
                    self.text(px_pos, top + 1., 13. * cw, "(protected)", T::RED);
                }
            }
            self.hit(
                area,
                Action::Module(i),
                format!("{backing}  {}  {obs}", m.name),
            );
        }
    }

    pub(super) fn memory(&mut self, a: &App, y: f32, end: f32) {
        if !a.target.is_attached() && a.processes_ready && !a.processes.is_empty() {
            self.processes(a, y, end, true);
            return;
        }
        let os = &a.snapshot.win32_etw;
        let h = ((end - y) * 0.32).clamp(110., 215.);
        let w = self.w;
        self.text_styled(12., y + 6., w / 2. - 20., "OS memory", T::FG_BRIGHT, true);
        for (j, (name, label, v)) in [
            ("free_ram_pct", "Free RAM", os.free_ram_pct),
            ("commit_pct", "Commit", os.commit_pct),
            (
                "soft_page_faults_per_sec",
                "Soft faults / s",
                os.soft_page_faults_per_sec,
            ),
            (
                "hard_page_faults_per_sec",
                "Hard faults / s",
                os.hard_page_faults_per_sec,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let m = (os.available_metrics.iter().any(|k| k == name) && v >= 0.).then_some(v);
            let top = y + 28. + 21. * j as f32;
            let val_color = match (j, m) {
                (0, Some(x)) if x < 10. => T::RED,
                (0, Some(x)) if x < 20. => T::YELLOW,
                (0, Some(_)) => T::GREEN,
                (1, Some(x)) if x >= 90. => T::RED,
                (1, Some(x)) if x >= 80. => T::YELLOW,
                (1, Some(_)) => T::CYAN,
                (3, Some(x)) if x >= 20. => T::RED,
                (3, Some(x)) if x >= 5. => T::YELLOW,
                (_, Some(_)) => T::FG,
                (_, None) => T::FG_DIM,
            };
            self.text(12., top, 145., label, T::FG_DIM);
            self.text_styled(
                160.,
                top,
                112.,
                format!("{}{}", value(m), if j < 2 { "%" } else { "" }),
                val_color,
                m.is_some(),
            );
            if j < 2 {
                self.meter(
                    Box2(270., top + 5., (w / 2. - 290.).max(20.), 8.),
                    m,
                    val_color,
                );
            }
        }
        self.divider(w / 2., y, h);
        self.plot(
            Box2(w / 2., y, w / 2., h),
            "Page faults / s",
            &[Series("", Some(&a.history.page_faults_per_sec), T::YELLOW)],
            None,
            1.,
        );
        let y = y + h;
        self.rule(y);
        let arena = bumpalo::Bump::new();
        let count = tab_memory::memory_rows(&arena, a, 0, 0, false).total;
        let range = self.range(y + 6., end - y - 6., count, a.selected_row);
        let rows = tab_memory::memory_rows(&arena, a, range.start, range.len(), false);
        for (j, line) in rows.visible.iter().enumerate() {
            let top = y + 6. + j as f32 * 20.;
            let idx = j + range.start;
            if idx == a.selected_row {
                self.fill(Box2(5., top, w - 22., 20.), T::BG_ROW_HI);
                self.fill(Box2(5., top, 2.5, 20.), T::CYAN);
                self.selected = line.to_string();
            }
            self.spans(line, 10., top, w - 30.);
            self.hit(
                Box2(5., top, w - 22., 20.),
                Action::Select(idx),
                line.to_string(),
            );
        }
    }

    pub(super) fn advisor(&mut self, a: &App, mut y: f32, end: f32) {
        let d = &a.snapshot.advisor;
        let w = self.w;
        if !tab_advisor::report_available(d) {
            self.text_styled(
                12.,
                y + 8.,
                w - 24.,
                "Collecting diagnostic evidence",
                T::FG_BRIGHT,
                true,
            );
            self.text(
                12.,
                y + 36.,
                w - 24.,
                if d.evidence_gate_reason.is_empty() {
                    format!(
                        "Requires at least {} samples and active load.",
                        a.config.advisor.min_samples.max(10)
                    )
                } else {
                    d.evidence_gate_reason.clone()
                },
                T::FG,
            );
            return;
        }
        let arena = bumpalo::Bump::new();
        let cols = ((w - 32.) / self.cw) as u16;
        let accent = if a.advisor_high_count() > 0 {
            T::RED
        } else {
            T::CYAN
        };
        self.fill(Box2(0., y, w, 28.), T::BG_ELEV);
        self.fill(Box2(0., y, 3., 28.), accent);
        self.text_styled(
            12.,
            y + 5.,
            w - 24.,
            format!(
                "PRIMARY VERDICT   {}   ({} samples)",
                d.verdict_label, a.snapshot.pmu_sample_count
            ),
            T::FG_BRIGHT,
            true,
        );
        y += 32.;
        for line in tab_advisor::wrap_line(&arena, d.proof.as_str().into(), cols)
            .iter()
            .take(4)
        {
            self.spans(line, 12., y, w - 24.);
            y += 19.;
        }
        y += 5.;
        self.rule(y);
        y += 6.;
        let healthy = tab_advisor::healthy_panel_lines(&arena, d, cols, 4);
        let bottom = end - healthy.len() as f32 * 19. - 8.;
        if let Some(sel) = tab_advisor::selection(a) {
            let h = ((bottom - y) * 0.44).max(40.);
            for (j, i) in self.range(y, h, d.findings.len(), sel).enumerate() {
                let f = &d.findings[i];
                let top = y + j as f32 * 20.;
                let area = Box2(6., top, w - 24., 20.);
                let line = tab_advisor::finding_row(&arena, f, &d.proof, i == sel);
                if i == sel {
                    self.fill(area, T::BG_SELECT);
                    self.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                    self.selected = line.to_string();
                }
                self.spans(&line, 12., top + 1., w - 34.);
                self.hit(area, Action::Select(i), line.to_string());
            }
            y += h;
            self.rule(y);
            y += 6.;
            for l in tab_advisor::finding_details(&arena, &d.findings[sel], &d.proof) {
                for line in tab_advisor::wrap_line(&arena, l, cols) {
                    if y + 18. > bottom {
                        break;
                    }
                    self.spans(&line, 12., y, w - 24.);
                    y += 19.;
                }
            }
        }
        self.rule(bottom);
        for (i, l) in healthy.iter().enumerate() {
            self.spans(l, 12., bottom + 4. + i as f32 * 19., w - 24.);
        }
    }

    pub(super) fn threads(&mut self, a: &App, mut y: f32, end: f32) {
        let ps = &a.snapshot.win32_etw.present_etw;
        let w = self.w;
        if ps.degraded_reason.is_none()
            && ps.fps.is_finite()
            && ps.fps > 0.
            && ps.frametime_avg_ms > 0.
        {
            let h = (end - y) * 0.29;
            self.plot(
                Box2(0., y, w, h),
                "Frame time",
                &[Series("ms", Some(&a.history.frametime_ms), T::CYAN)],
                None,
                1.,
            );
            y += h;
            let cw = self.cw;
            let mut sx = 12.;
            let stats: &[(String, Color, bool)] = &[
                (format!("FPS {:.1}   ", ps.fps), T::GREEN, true),
                (format!("P50 {:.2}   ", ps.frametime_p50_ms), T::FG, false),
                (
                    format!("P95 {:.2}   ", ps.frametime_p95_ms),
                    if ps.frametime_p95_ms >= 25. {
                        T::YELLOW
                    } else {
                        T::FG
                    },
                    false,
                ),
                (
                    format!("P99 {:.2}   ", ps.frametime_p99_ms),
                    if ps.frametime_p99_ms >= 33. {
                        T::RED
                    } else if ps.frametime_p99_ms >= 20. {
                        T::YELLOW
                    } else {
                        T::FG
                    },
                    ps.frametime_p99_ms >= 20.,
                ),
                (
                    format!("P99.9 {:.2} ms   ", ps.frametime_p999_ms),
                    if ps.frametime_p999_ms >= 50. {
                        T::RED
                    } else if ps.frametime_p999_ms >= 30. {
                        T::YELLOW
                    } else {
                        T::FG
                    },
                    false,
                ),
                (
                    format!(
                        "{}   {} correlated spikes",
                        ps.flip_mode,
                        ps.spike_correlations.len()
                    ),
                    T::FG_DIM,
                    false,
                ),
            ];
            for (txt, col, bold) in stats {
                let sw = txt.chars().count() as f32 * cw;
                if sx + sw < w - 12. {
                    self.text_styled(sx, y, sw + 4., txt, *col, *bold);
                }
                sx += sw;
            }
        } else {
            self.text(
                12.,
                y + 2.,
                w - 24.,
                ps.degraded_reason
                    .as_deref()
                    .unwrap_or("Waiting for Present ETW frames"),
                T::FG_DIM,
            );
        }
        y += 24.;
        if let Some((sec, ms, reason)) = ps.spike_correlations.last() {
            let text = format!("Last spike   {ms:.2} ms at {sec}s    {reason}");
            self.text(12., y, w - 24., &text, T::YELLOW);
            self.hit(Box2(12., y, w - 24., 20.), Action::Copy, text);
            y += 22.;
        }
        self.rule(y);
        self.key_buttons(
            7.,
            y + 4.,
            &[
                ('s', "S", "Sort"),
                ('a', "A", "Affinity"),
                ('R', "Shift+R", "Revert"),
            ],
            None,
        );
        y += 31.;
        #[cfg(not(windows))]
        self.text(
            12.,
            y,
            w - 24.,
            "Thread sampling requires Windows.",
            T::FG_DIM,
        );
        #[cfg(windows)]
        {
            use super::super::tab_threads as threads;
            let arena = bumpalo::Bump::new();
            let view = &a.snapshot.thread_view;
            if let Some(err) = &view.error {
                self.text(12., y, w - 24., err, T::YELLOW);
                return;
            }
            let rows = super::super::tab_threads::sorted_rows(a);
            if rows.is_empty() {
                self.button(
                    7.,
                    y,
                    w - 14.,
                    "No threads observed    -    P  Attach target",
                    T::CYAN,
                    key('p'),
                );
                return;
            }
            self.text(
                12.,
                y,
                w - 24.,
                format!(
                    "    TID     CPU%    CtxSw/s   Core   Pri   State / wait          SMT eligible   Name   (Sort {:?})",
                    a.thread_sort
                ),
                T::FG_DIM,
            );
            y += 21.;
            let sel = a.selected_row.min(rows.len() - 1);
            let cw = self.cw;
            for (j, i) in self.range(y, end - y - 24., rows.len(), sel).enumerate() {
                let r = rows[i];
                let top = y + j as f32 * 20.;
                let area = Box2(6., top, w - 24., 20.);
                let is_sel = i == sel;
                let state = threads::state_label(&arena, r);
                let name = threads::name_label(&arena, r);
                if is_sel {
                    self.fill(area, T::BG_SELECT);
                    self.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                    self.selected = format!("{}  {}", r.identity.tid, name);
                }
                let cpu_col = match r.cpu_pct {
                    Some(v) if v >= 80. => T::RED,
                    Some(v) if v >= 40. => T::ORANGE,
                    Some(v) if v >= 15. => T::YELLOW,
                    Some(_) => T::FG,
                    None => T::FG_DIM,
                };
                let state_col = if state.starts_with("Run") {
                    T::GREEN
                } else if state.starts_with("Wait") {
                    T::YELLOW
                } else {
                    T::FG_DIM
                };
                let (smt_txt, smt_col) = match r.smt_eligible {
                    Some(true) => ("Yes", T::CYAN),
                    Some(false) => ("No", T::FG_DIM),
                    None => ("N/A", T::FG_MUTED),
                };
                let mut cx = 12.;
                self.text(
                    cx,
                    top + 1.,
                    8. * cw,
                    format!("{:>7}", r.identity.tid),
                    T::FG_DIM,
                );
                cx += 8. * cw;
                self.text_styled(
                    cx,
                    top + 1.,
                    9. * cw,
                    format!("{:>8}", value(r.cpu_pct)),
                    cpu_col,
                    r.cpu_pct.is_some_and(|v| v >= 40.),
                );
                cx += 9. * cw;
                self.text(
                    cx,
                    top + 1.,
                    12. * cw,
                    format!("{:>10}", value(r.switches_per_sec)),
                    T::FG,
                );
                cx += 13. * cw;
                self.text(
                    cx,
                    top + 1.,
                    7. * cw,
                    format!("{:>4}", r.current_cpu.map_or("-".into(), |c| c.to_string())),
                    T::CYAN,
                );
                cx += 7. * cw;
                self.text(
                    cx,
                    top + 1.,
                    6. * cw,
                    format!("{:>3}", r.base_priority),
                    T::FG_DIM,
                );
                cx += 6. * cw;
                self.text(cx, top + 1., 22. * cw, format!("{state:<22.22}"), state_col);
                cx += 23. * cw;
                self.text(cx, top + 1., 14. * cw, format!("{smt_txt:<14}"), smt_col);
                cx += 14. * cw;
                self.text_styled(
                    cx,
                    top + 1.,
                    (w - cx - 22.).max(0.),
                    name,
                    if is_sel { T::FG_BRIGHT } else { T::FG },
                    is_sel,
                );
                self.hit(
                    area,
                    Action::Select(i),
                    format!("TID {}  {state}  {name}", r.identity.tid),
                );
            }
            let r = rows[sel];
            self.text(
                12.,
                end - 22.,
                w - 24.,
                format!(
                    "TID {}    Start {}    Affinity {}    {}",
                    r.identity.tid,
                    threads::address_label(&arena, r),
                    threads::affinity_label(&arena, r),
                    threads::name_label(&arena, r)
                ),
                T::FG_DIM,
            );
        }
    }
}

impl Scene {
    pub(super) fn profiler(&mut self, a: &App, mut y: f32, end: f32) {
        let w = self.w;
        let ui = &a.profiler_ui;
        let burst = &a.ibs_burst;
        let etw = prof::has_etw_content(a);
        let focus = prof::effective_focus(a);
        let on = ui.domain == ProfilerDomain::OnCpu;
        let filter_x = self.buttons(
            7.,
            y + 4.,
            &[
                (
                    'e',
                    if ui.etw_active {
                        "E Stop ETW"
                    } else {
                        "E Start ETW"
                    },
                ),
                ('o', ui.domain.label()),
                ('v', ui.layout.label()),
                ('t', ui.scope.label()),
                ('/', "/ Filter"),
            ],
        ) + 10.;
        if w - filter_x > 60. {
            self.panel(
                Box2(filter_x, y + 4., (w - filter_x - 10.).min(320.), 20.),
                Color::Rgb(0x0d, 0x10, 0x15),
                if ui.filter_active { T::CYAN } else { T::BORDER },
                2.,
            );
            self.text_styled(
                filter_x + 6.,
                y + 5.,
                (w - filter_x - 22.).min(308.),
                format!(
                    "{}{}",
                    ui.filter_query,
                    if ui.filter_active { "_" } else { "" }
                ),
                T::FG_BRIGHT,
                false,
            );
        }
        y += 32.;
        self.rule(y);
        let split = if etw && burst.has_content() {
            y + (end - y) * 0.55
        } else if burst.has_content() {
            y
        } else {
            end - 64.
        };
        let cw = self.cw;
        let hot_color = |pct: f64| {
            if pct >= 15.0 {
                T::RED
            } else if pct >= 5.0 {
                T::YELLOW
            } else if pct >= 1.0 {
                T::CYAN
            } else {
                T::FG
            }
        };
        if let Some(s) = a.snapshot.profiler.as_ref().filter(|_| etw) {
            self.text_styled(
                12.,
                y + 5.,
                w - 24.,
                format!(
                    "ETW    {} on-CPU samples    {} waits    {:.1} ms blocked    {}",
                    s.on_cpu_samples,
                    s.off_cpu_events,
                    s.off_cpu_total_ms,
                    s.status.degraded_reason().unwrap_or("")
                ),
                T::FG_BRIGHT,
                true,
            );
            y += 28.;
            let mut render_list =
                |heading: &str,
                 count: usize,
                 draw_row: &mut dyn FnMut(&mut Scene, usize, f32, bool)| {
                    self.text(12., y, w - 24., heading, T::FG_DIM);
                    if count == 0 {
                        self.text(
                            12.,
                            y + 23.,
                            w - 24.,
                            "No observations in this scope and filter",
                            T::FG_DIM,
                        );
                        return;
                    }
                    let sel = ui.selected_row.min(count - 1);
                    let scrollbar = self.scroll;
                    let first = self.first_row;
                    for (j, i) in self.range(y + 21., split - y - 24., count, sel).enumerate() {
                        draw_row(
                            self,
                            i,
                            y + 21. + j as f32 * 20.,
                            focus == ProfilerFocus::Etw && i == sel,
                        );
                    }
                    if focus != ProfilerFocus::Etw {
                        self.first_row = first;
                        self.scroll = scrollbar;
                    }
                };
            if ui.layout == ProfilerLayout::CallTree {
                let rows = prof::flatten_visible_tree(
                    prof::active_tree_roots(s, ui.domain),
                    ui.scope,
                    &ui.filter_query,
                    &ui.collapsed_nodes,
                );
                render_list(
                    if on {
                        "  Total     Self      Samples     Call tree"
                    } else {
                        "  Total     Self   Blocked ms     Call tree"
                    },
                    rows.len(),
                    &mut |sc, i, top, is_sel| {
                        let r = &rows[i];
                        let n = r.node;
                        let area = Box2(6., top, w - 24., 20.);
                        if is_sel {
                            sc.fill(area, T::BG_SELECT);
                            sc.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                            sc.selected = format!("{}!{}", n.module, n.name);
                        }
                        let glyph = if !r.has_children {
                            "·"
                        } else if r.collapsed {
                            ">"
                        } else {
                            "v"
                        };
                        let mut cx = 12.;
                        sc.text_styled(
                            cx,
                            top + 1.,
                            9. * cw,
                            format!("{:6.1}%", n.total_pct),
                            hot_color(n.total_pct),
                            n.total_pct >= 5.0,
                        );
                        cx += 9. * cw;
                        sc.text_styled(
                            cx,
                            top + 1.,
                            9. * cw,
                            format!("{:6.1}%", n.self_pct),
                            hot_color(n.self_pct),
                            n.self_pct >= 5.0,
                        );
                        cx += 9. * cw;
                        sc.text(
                            cx,
                            top + 1.,
                            14. * cw,
                            format!("{:10.1}", n.total_value),
                            T::FG_DIM,
                        );
                        cx += 14. * cw + (r.depth.min(24) as f32 * 12.);
                        let prefix = format!("{glyph} {}!", n.module);
                        let pw = prefix.chars().count() as f32 * cw;
                        sc.text(cx, top + 1., pw + 2., prefix, T::FG_DIM);
                        sc.text_styled(
                            cx + pw,
                            top + 1.,
                            (w - cx - pw - 22.).max(0.),
                            &n.name,
                            if is_sel { T::FG_BRIGHT } else { T::FG },
                            is_sel,
                        );
                        sc.hit(
                            area,
                            Action::Etw(i),
                            format!("{:.1}%  {}!{}", n.total_pct, n.module, n.name),
                        );
                    },
                );
            } else if on {
                let rows = prof::filtered_on_cpu_flat(&s.on_cpu_flat, ui.scope, &ui.filter_query);
                render_list(
                    "  Self     Samples    Tier    Module                  Function",
                    rows.len(),
                    &mut |sc, i, top, is_sel| {
                        let r = rows[i];
                        let area = Box2(6., top, w - 24., 20.);
                        if is_sel {
                            sc.fill(area, T::BG_SELECT);
                            sc.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                            sc.selected = format!("{}!{}", r.module, r.name);
                        }
                        let tier = prof::tier_tag(r.tier);
                        let tier_col = if tier.contains("PDB") {
                            T::GREEN
                        } else if tier.contains("EXP") {
                            T::CYAN
                        } else {
                            T::YELLOW
                        };
                        let mut cx = 12.;
                        sc.text_styled(
                            cx,
                            top + 1.,
                            9. * cw,
                            format!("{:6.1}%", r.self_pct),
                            hot_color(r.self_pct),
                            r.self_pct >= 5.0,
                        );
                        cx += 9. * cw;
                        sc.text(
                            cx,
                            top + 1.,
                            11. * cw,
                            format!("{:9}", r.samples),
                            T::FG_DIM,
                        );
                        cx += 12. * cw;
                        sc.text(cx, top + 1., 8. * cw, format!("{tier:<7}"), tier_col);
                        cx += 8. * cw;
                        sc.text(
                            cx,
                            top + 1.,
                            24. * cw,
                            format!("{:<23}", r.module),
                            T::FG_DIM,
                        );
                        cx += 24. * cw;
                        sc.text_styled(
                            cx,
                            top + 1.,
                            (w - cx - 22.).max(0.),
                            &r.name,
                            if is_sel { T::FG_BRIGHT } else { T::FG },
                            is_sel,
                        );
                        sc.hit(
                            area,
                            Action::Etw(i),
                            format!("{:.1}%  {}!{}", r.self_pct, r.module, r.name),
                        );
                    },
                );
            } else {
                let rows = prof::filtered_off_cpu_flat(&s.off_cpu_flat, ui.scope, &ui.filter_query);
                render_list(
                    "  Blocked ms    Wakes    Top waker                Module / function",
                    rows.len(),
                    &mut |sc, i, top, is_sel| {
                        let r = rows[i];
                        let area = Box2(6., top, w - 24., 20.);
                        if is_sel {
                            sc.fill(area, T::BG_SELECT);
                            sc.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                            sc.selected = format!("{}!{}", r.module, r.name);
                        }
                        let mut cx = 12.;
                        sc.text_styled(
                            cx,
                            top + 1.,
                            14. * cw,
                            format!("{:10.2} ms", r.blocked_ms),
                            if r.blocked_ms >= 500. {
                                T::RED
                            } else if r.blocked_ms >= 100. {
                                T::YELLOW
                            } else {
                                T::CYAN
                            },
                            r.blocked_ms >= 100.,
                        );
                        cx += 15. * cw;
                        sc.text(cx, top + 1., 8. * cw, format!("{:6}", r.wakes), T::FG_DIM);
                        cx += 9. * cw;
                        sc.text(
                            cx,
                            top + 1.,
                            25. * cw,
                            format!("{:<24}", r.top_waker.as_deref().unwrap_or("unattributed")),
                            T::FG_DIM,
                        );
                        cx += 25. * cw;
                        let mod_p = format!("{}!", r.module);
                        let mw = mod_p.chars().count() as f32 * cw;
                        sc.text(cx, top + 1., mw + 2., mod_p, T::FG_DIM);
                        sc.text_styled(
                            cx + mw,
                            top + 1.,
                            (w - cx - mw - 22.).max(0.),
                            &r.name,
                            if is_sel { T::FG_BRIGHT } else { T::FG },
                            is_sel,
                        );
                        sc.hit(
                            area,
                            Action::Etw(i),
                            format!("{:.1} ms  {}!{}", r.blocked_ms, r.module, r.name),
                        );
                    },
                );
            }
        } else if !burst.has_content() {
            self.text_styled(
                12.,
                y + 20.,
                w - 24.,
                "Function profiler",
                T::FG_BRIGHT,
                true,
            );
            self.button(
                7.,
                y + 54.,
                w - 14.,
                "P   Attach a process to inspect on-CPU samples and off-CPU waits",
                T::CYAN,
                key('p'),
            );
            self.text(
                12.,
                y + 86.,
                w - 24.,
                "E   Start ETW      V   Flat / call tree      O   On / off CPU      Enter   Expand or collapse",
                T::FG,
            );
            self.text(
                12.,
                y + 118.,
                w - 24.,
                "F   Run a hardware burst. Live PCM pauses during capture and resumes afterward.",
                T::FG,
            );
        }
        let mut y = split;
        self.rule(y);
        self.buttons(
            7.,
            y + 4.,
            &[
                ('f', "F Burst"),
                ('M', burst.selected_kind.label()),
                (
                    'l',
                    if burst.duration_sec == 5 {
                        "5 seconds"
                    } else {
                        "10 seconds"
                    },
                ),
            ],
        );
        y += 29.;
        if let Some(progress) = &burst.active {
            self.button(
                7.,
                y,
                w - 14.,
                &format!(
                    "{}    {} s remaining    Esc  Cancel",
                    progress.phase.label(),
                    progress.remaining_sec
                ),
                T::YELLOW,
                Action::Key(KeyCode::Esc),
            );
            return;
        }
        if let Some(msg) = &burst.last_pcm_note {
            self.text(12., y, w - 24., msg, T::YELLOW);
            y += 20.;
        }
        if let Some(msg) = &burst.last_error {
            self.text(12., y, w - 24., msg, T::RED);
            y += 20.;
        }
        if let Some(r) = &burst.last_report {
            self.text_styled(
                12.,
                y,
                w - 24.,
                format!(
                    "{}   {} samples    {}    {}",
                    r.kind.label(),
                    r.total_samples,
                    r.to_burst_result().summary,
                    r.warnings.join(" · ")
                ),
                T::FG_BRIGHT,
                true,
            );
            y += 21.;
            let rows = &r.hot_functions;
            let sel = burst.selected_row.min(rows.len().saturating_sub(1));
            let scrollbar = self.scroll;
            let first = self.first_row;
            for (j, i) in self.range(y, end - y, rows.len(), sel).enumerate() {
                let f = &rows[i];
                let top = y + j as f32 * 20.;
                let area = Box2(6., top, w - 24., 20.);
                let is_sel = focus == ProfilerFocus::Ibs && sel == i;
                if is_sel {
                    self.fill(area, T::BG_SELECT);
                    self.fill(Box2(6., top, 2.5, 20.), T::CYAN);
                    self.selected = format!("{}!{}", f.module, f.function);
                }
                let mut cx = 12.;
                self.text_styled(
                    cx,
                    top + 1.,
                    9. * cw,
                    format!("{:6.1}%", f.metrics.sample_pct),
                    hot_color(f.metrics.sample_pct),
                    f.metrics.sample_pct >= 5.0,
                );
                cx += 9. * cw;
                self.text(
                    cx,
                    top + 1.,
                    10. * cw,
                    format!("{:>8}", f.metrics.samples),
                    T::FG_DIM,
                );
                cx += 11. * cw;
                self.text(
                    cx,
                    top + 1.,
                    29. * cw,
                    format!("{:<28}", prof::format_stall_summary(f)),
                    T::CYAN,
                );
                cx += 30. * cw;
                let mod_p = format!("{}!", f.module);
                let mw = mod_p.chars().count() as f32 * cw;
                self.text(cx, top + 1., mw + 2., mod_p, T::FG_DIM);
                self.text_styled(
                    cx + mw,
                    top + 1.,
                    (w - cx - mw - 22.).max(0.),
                    &f.function,
                    if is_sel { T::FG_BRIGHT } else { T::FG },
                    is_sel,
                );
                self.hit(
                    area,
                    Action::Ibs(i),
                    format!("{:.1}%  {}!{}", f.metrics.sample_pct, f.module, f.function),
                );
            }
            if focus != ProfilerFocus::Ibs {
                self.first_row = first;
                self.scroll = scrollbar;
            }
        }
    }
}
