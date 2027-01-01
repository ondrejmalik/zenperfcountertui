use super::*;
use tab_overview as overview;

impl Scene {
    pub(super) fn layout(&mut self, a: &mut App) {
        if let Some(modal) = a.open_modal {
            return self.dialog(a, modal);
        }
        let w = self.w;
        let h = self.h;
        self.fill(Box2(0., 0., w, 52.), T::BG_ELEV);
        self.fill(Box2(0., h - 26., w, 26.), T::BG_ELEV);
        self.rule(25.);
        self.rule(51.);
        self.rule(h - 26.);
        self.text_styled(10., 4., 66., "zen2top", T::FG_BRIGHT, true);
        let (target, target_color) = match &a.target {
            TargetState::SystemWide => ("SYSTEM-WIDE".into(), T::CYAN),
            TargetState::Waiting { name } => (format!("Waiting: {name}"), T::YELLOW),
            TargetState::Attached { pid, name } => (format!("{name} ({pid})"), T::FG_BRIGHT),
        };
        let plan = chrome::format_plan_top_bar_label(a.pack_plan.as_ref(), a.no_pmu);
        let mux_groups = a.pack_plan.as_ref().map_or(0, |p| p.mux_groups);
        let plan_color = chrome::Theme::mux_style(mux_groups, a.no_pmu)
            .fg
            .unwrap_or(T::FG_DIM);
        let base = a
            .active_baseline
            .as_ref()
            .map_or("none", |b| b.name.as_str());
        let mismatch = a.active_baseline.as_ref().is_some_and(|b| {
            a.pack_plan
                .as_ref()
                .is_some_and(|p| b.mux_groups != p.mux_groups)
        });
        let status_label = if a.contention.is_some() {
            (
                "PMC LOCKED".to_owned(),
                T::RED,
                Some(Color::Rgb(0x28, 0x16, 0x19)),
            )
        } else if let Some((_, rem)) = &a.burst_remaining {
            (
                format!("BURST {rem}s"),
                T::CYAN,
                Some(Color::Rgb(0x13, 0x22, 0x28)),
            )
        } else if let Some(rem) = a.timed_capture_remaining_sec {
            (
                format!("CAPTURE {rem}s"),
                T::CYAN,
                Some(Color::Rgb(0x13, 0x22, 0x28)),
            )
        } else if a.paused {
            ("PAUSED".to_owned(), T::YELLOW, None)
        } else {
            ("LIVE".to_owned(), T::GREEN, None)
        };
        let status_w = (status_label.0.chars().count() as f32 * self.cw + 28.).max(72.);
        let status_x = w - status_w - 4.;

        let target_w =
            ((target.chars().count() as f32 * self.cw) + 18.).clamp(108., (w * 0.24).min(300.));
        self.divider(78., 5., 15.);
        self.button(82., 2., target_w, &target, target_color, key('p'));
        let mut x = 82. + target_w;
        if let Some(badge) = a.core_scope.short_badge() {
            let bw = self.badge(x + 2., 4., &badge, T::CYAN, T::BG_SELECT);
            x += bw + 6.;
        }
        self.divider(x, 5., 15.);
        let plan_w = (plan.chars().count() as f32 * self.cw + 18.).clamp(120., 240.);
        self.button(x + 2., 2., plan_w, &plan, plan_color, key('m'));
        x += plan_w + 4.;
        self.divider(x, 5., 15.);
        let ghz_str = match a.snapshot.eff_ghz.filter(|_| !a.no_pmu) {
            Some(g) => format!("{g:.2} GHz"),
            None => "GHz N/A".into(),
        };
        let ghz_w = (ghz_str.chars().count() as f32 * self.cw + 16.).max(80.);
        self.text(
            x + 8.,
            4.,
            ghz_w - 8.,
            ghz_str,
            if a.no_pmu { T::FG_DIM } else { T::FG_BRIGHT },
        );
        x += ghz_w;
        self.divider(x, 5., 15.);
        let base_avail = (status_x - x - 8.).max(0.);
        if base_avail > 50. {
            let prefix_w = "Base: ".len() as f32 * self.cw;
            self.text(x + 8., 4., prefix_w + 2., "Base:", T::FG_DIM);
            let mut bx = x + 8. + prefix_w;
            let name_color = if a.active_baseline.is_some() {
                T::FG_BRIGHT
            } else {
                T::FG_DIM
            };
            let diff_w = if mismatch {
                "MUX DIFF".len() as f32 * (self.cw * 0.92) + 18.
            } else {
                0.
            };
            let name_w = (status_x - bx - diff_w - 8.).max(0.);
            self.text(bx, 4., name_w, base, name_color);
            if mismatch && bx + name_w + diff_w <= status_x - 2. {
                bx += (base.chars().count() as f32 * self.cw + 8.).min(name_w);
                self.badge(
                    bx,
                    4.,
                    "MUX DIFF",
                    Color::Rgb(0xfe, 0xe2, 0xe2),
                    Color::Rgb(0x78, 0x20, 0x2e),
                );
            }
            self.hit(
                Box2(x + 2., 2., base_avail, 22.),
                key('b'),
                format!("Base: {base}"),
            );
        }
        if let Some(bg) = status_label.2 {
            self.panel(Box2(status_x, 3., status_w, 19.), bg, status_label.1, 3.);
            self.text_ex(
                Box2(status_x, 2., status_w, 20.),
                status_label.0.clone(),
                status_label.1,
                true,
                gpui::TextAlign::Center,
                12.,
            );
        } else {
            if !a.paused {
                self.fill_rgba(Box2(status_x + 8., 9., 6., 6.), rgba_alpha(T::GREEN, 0.95));
            }
            self.text_styled(
                status_x + if a.paused { 8. } else { 20. },
                4.,
                status_w - 22.,
                status_label.0.clone(),
                status_label.1,
                true,
            );
        }
        self.hit(
            Box2(status_x, 2., status_w, 22.),
            Action::Pause,
            status_label.0,
        );
        let mut left = 5.;
        let hi_count = a.advisor_high_count();
        for tab in Tab::ALL {
            let badge_txt = if tab == Tab::Advisor && hi_count > 0 {
                format!(" ({hi_count})")
            } else {
                String::new()
            };
            let label = format!("{} {}", tab.number(), tab.label());
            let total_chars = label.chars().count() + badge_txt.chars().count();
            let width = total_chars as f32 * self.cw + if w < 1100. { 12. } else { 20. };
            let active = a.active_tab == tab;
            if active {
                self.fill(Box2(left, 26., width, 25.), T::BG_ROW_HI);
                self.fill(Box2(left + 4., 49.5, width - 8., 2.), T::CYAN);
            }
            self.text_styled(
                left + 6.,
                29.,
                label.chars().count() as f32 * self.cw + 4.,
                &label,
                if active { T::FG_BRIGHT } else { T::FG_DIM },
                active,
            );
            if !badge_txt.is_empty() {
                let bx = left + 6. + label.chars().count() as f32 * self.cw;
                self.text_styled(
                    bx,
                    29.,
                    badge_txt.chars().count() as f32 * self.cw + 4.,
                    &badge_txt,
                    T::RED,
                    true,
                );
            }
            self.hit(
                Box2(left, 27., width, 22.),
                key(char::from(b'0' + tab.number())),
                format!("{label}{badge_txt}"),
            );
            left += width;
        }
        let rate = format!("req {}", app::interval_label(a.interval_ms));
        let smoothing = format!("sm {}x", a.smooth_samples);
        let count = format!("#{}", a.snapshot.sample_count);
        let width_of = |s: &str| s.chars().count() as f32 * self.cw + 14.;
        let (rw, sw, nw) = (width_of(&rate), width_of(&smoothing), width_of(&count));
        let show_count = w - left > rw + sw + nw + 80.;
        let start = w - rw - sw - if show_count { nw } else { 0. };
        self.button(start, 27., rw, &rate, T::FG, key('i'));
        self.button(
            start + rw,
            27.,
            sw,
            &smoothing,
            if a.smooth_samples > 1 {
                T::CYAN
            } else {
                T::FG_DIM
            },
            key('w'),
        );
        if show_count {
            self.text(w - nw + 4., 29., nw - 4., count, T::FG_DIM);
        }
        let mut scope = a.core_scope.label().to_string();
        let cpu = format!("{scope}   {}", a.cpu_label);
        if cpu.chars().count() as f32 * self.cw + 24. <= start - left {
            scope = cpu;
        }
        let scope_color = if a.ccx_open || a.core_scope != CoreScopeFilter::All {
            T::CYAN
        } else {
            T::FG_DIM
        };
        self.button(
            left + 4.,
            27.,
            start - left - 6.,
            &scope,
            scope_color,
            key('c'),
        );
        let mut y = 52.;
        let banner = match a.status_banner() {
            Some(app::StatusBanner::PmcLocked { summary }) => Some((
                format!(" [LOCKED] Hardware PMCs occupied: {summary}   -   [u] Review / unlock"),
                'u',
                T::RED,
                Color::Rgb(0x28, 0x16, 0x19),
            )),
            Some(app::StatusBanner::BurstActive {
                label,
                remaining_sec,
            }) => Some((
                format!(" Hardware Burst [{label}]: {remaining_sec}s remaining (live PCM paused)"),
                '8',
                T::CYAN,
                Color::Rgb(0x13, 0x22, 0x28),
            )),
            Some(app::StatusBanner::WaitingTarget { name }) => Some((
                format!(
                    " Waiting for {name} to start... Streaming system-wide counters (Esc cancel)"
                ),
                'p',
                T::YELLOW,
                Color::Rgb(0x26, 0x20, 0x14),
            )),
            None => a.snapshot.pmu_unavailable_reason.as_ref().map(|message| {
                (
                    format!(" PMU unavailable: {message}"),
                    'm',
                    T::YELLOW,
                    Color::Rgb(0x26, 0x20, 0x14),
                )
            }),
        };
        if let Some((msg, k, fg, bg)) = banner {
            self.fill(Box2(0., y, w, 23.), bg);
            self.button(6., y, w - 12., &msg, fg, key(k));
            y += 23.;
            self.rule(y);
        }
        if a.ccx_open {
            y = self.cores(a, y + 2.);
        }
        let bottom = h - if a.status_message.is_some() { 50. } else { 29. };
        match a.active_tab {
            Tab::Overview | Tab::UPipe => self.overview(a, y, bottom),
            Tab::Cache => self.cache(a, y, bottom),
            Tab::Tlb => self.tlb(a, y, bottom),
            Tab::Memory => self.memory(a, y, bottom),
            Tab::Advisor => self.advisor(a, y, bottom),
            Tab::Threads => self.threads(a, y, bottom),
            Tab::Profiler => self.profiler(a, y, bottom),
        }
        let actions: &[(char, &str, &str)] = match a.active_tab {
            Tab::Overview => &[('s', "S", "Sources"), ('g', "G", "Gear")],
            Tab::UPipe => &[('v', "1", "Overview")],
            Tab::Cache => &[('v', "V", "+CPI")],
            Tab::Memory => &[('v', "V", "VA map")],
            Tab::Tlb => &[('r', "R", "Refresh"), ('s', "S", "Sort")],
            Tab::Advisor => &[('b', "B", "Baseline")],
            Tab::Threads => &[('s', "S", "Sort"), ('a', "A", "Affinity")],
            Tab::Profiler => &[('s', "S", "Focus"), ('r', "R", "Clear")],
        };
        let mut bx = self.key_buttons(
            6.,
            h - 24.,
            &[
                ('p', "P", "Process"),
                ('m', "M", "Packs"),
                ('b', "B", "Base"),
                ('c', "C", "CCX"),
                ('?', "?", "Help"),
            ],
            a.ccx_open.then_some('c'),
        );
        self.divider(bx + 2., h - 20., 14.);
        bx += 10.;
        let tab_actions: Vec<(char, &str, &str)> = actions
            .iter()
            .map(|&(k, keycap, lbl)| {
                (
                    if a.active_tab == Tab::UPipe && k == 'v' {
                        '1'
                    } else {
                        k
                    },
                    keycap,
                    lbl,
                )
            })
            .collect();
        self.key_buttons(
            bx,
            h - 24.,
            &tab_actions,
            (a.active_tab == Tab::Cache && a.cache_show_cpi).then_some('v'),
        );
        self.key_buttons(w - 88., h - 24., &[('q', "Q", "Quit")], None);
        if let Some(msg) = &a.status_message {
            self.fill(Box2(0., h - 48., w, 21.), T::BG_SELECT);
            self.text(12., h - 47., w - 24., msg, T::FG_BRIGHT);
        }
    }

    fn cores(&mut self, a: &App, y: f32) -> f32 {
        if a.no_pmu {
            self.text_styled(8., y, self.w - 16., "CCX / SMT Strip", T::FG_BRIGHT, true);
            self.text(
                8.,
                y + 19.,
                self.w - 16.,
                "PMU disabled: CCX and SMT metrics N/A",
                T::FG_DIM,
            );
            let bottom = y + 39.;
            self.rule(bottom);
            return bottom + 2.;
        }

        let fmt_opt = |v: Option<f64>, prec: usize, suffix: &str| {
            v.filter(|x| x.is_finite() && *x >= 0.0)
                .map_or_else(|| "N/A".to_string(), |x| format!("{x:.prec$}{suffix}"))
        };
        let cw = self.cw;
        let has_dram = a.has_pack(MetricPack::DcDemand);
        let left_w = (49. * cw + 16.).min(self.w * 0.45);
        let split = self.w - left_w >= 460.;
        let right_x = if split { left_w + 1. } else { 0. };
        let right_w = if split { self.w - right_x } else { self.w };

        // Left CCX summary table matching chrome::build_ccx_strip_layout.
        let hdr_text = format!(
            "{:<4} {:>4} {:>5} {:>5} {:>6} {:>6} {:>5} {:>4}",
            "CCX", "CPUs", "IPC", "GHz", "L3Hit", "L3Lat", "DRAM", "C0%"
        );
        self.text(8., y, left_w - 12., hdr_text, T::FG_DIM);
        let mut left_y = y + 20.;
        if a.snapshot.ccx_summary.is_empty() {
            self.text(8., left_y, left_w - 12., "CCX counters N/A", T::FG_DIM);
            left_y += 20.;
        } else {
            for ccx in &a.snapshot.ccx_summary {
                let selected = a.core_scope == CoreScopeFilter::Ccx(ccx.ccx_id);
                if selected {
                    self.fill(Box2(0., left_y, left_w, 20.), T::BG_SELECT);
                    self.fill(Box2(0., left_y, 2.5, 20.), T::CYAN);
                }
                let prefix = if selected {
                    format!("▸CCX{:<1}", ccx.ccx_id)
                } else {
                    format!(" CCX{:<1}", ccx.ccx_id)
                };
                let ipc_color = ccx.ipc.map_or(T::FG_DIM, |v| {
                    chrome::severity_style(v, 0.80, 0.55, true)
                        .fg
                        .unwrap_or(T::FG)
                });
                let lat_color = ccx.l3_lat_cyc.map_or(T::FG_DIM, |v| {
                    chrome::severity_style(v, 220.0, 270.0, false)
                        .fg
                        .unwrap_or(T::FG)
                });
                let dram_str = if has_dram {
                    fmt_opt(ccx.dram_mpki, 2, "")
                } else {
                    "--".to_string()
                };
                let cols: &[(f32, String, Color, bool)] = &[
                    (
                        5.,
                        prefix,
                        if selected { T::CYAN } else { T::FG_BRIGHT },
                        true,
                    ),
                    (5., format!("{:>3}T", ccx.cpu_count), T::FG_DIM, false),
                    (
                        6.,
                        format!("{:>5}", fmt_opt(ccx.ipc, 2, "")),
                        ipc_color,
                        false,
                    ),
                    (
                        6.,
                        format!("{:>5}", fmt_opt(ccx.eff_ghz, 2, "")),
                        T::FG,
                        false,
                    ),
                    (
                        7.,
                        format!("{:>6}", fmt_opt(ccx.l3_hit_pct, 1, "%")),
                        if ccx.l3_hit_pct.is_some() {
                            tab_cache::FETCH_AMBER
                        } else {
                            T::FG_DIM
                        },
                        false,
                    ),
                    (
                        7.,
                        format!("{:>6}", fmt_opt(ccx.l3_lat_ns, 0, "ns")),
                        lat_color,
                        false,
                    ),
                    (
                        6.,
                        format!("{:>5}", dram_str),
                        if has_dram && ccx.dram_mpki.is_some() {
                            tab_cache::DATA_ROSE
                        } else {
                            T::FG_MUTED
                        },
                        false,
                    ),
                    (
                        5.,
                        format!("{:>4}", fmt_opt(ccx.c0_pct, 0, "%")),
                        T::FG_DIM,
                        false,
                    ),
                ];
                let mut cx = 8.;
                for (chars, text, color, bold) in cols {
                    let col_w = (chars * cw).min((left_w - cx).max(0.));
                    if col_w > 0. {
                        self.text_styled(cx, left_y + 1., col_w + 4., text.clone(), *color, *bold);
                    }
                    cx += chars * cw;
                }
                self.hit(
                    Box2(0., left_y, left_w, 20.),
                    Action::Scope(CoreScopeFilter::Ccx(ccx.ccx_id)),
                    format!(
                        "CCX{}   {}T   IPC {}   GHz {}   L3 {}%   {}ns   DRAM {}",
                        ccx.ccx_id,
                        ccx.cpu_count,
                        fmt_opt(ccx.ipc, 2, ""),
                        fmt_opt(ccx.eff_ghz, 2, ""),
                        fmt_opt(ccx.l3_hit_pct, 1, ""),
                        fmt_opt(ccx.l3_lat_ns, 0, ""),
                        dram_str
                    ),
                );
                left_y += 20.;
            }
        }

        // Right wide horizontal CCX / SMT core grid matching chrome.rs.
        let right_y0 = if split {
            y
        } else {
            self.rule(left_y + 1.);
            left_y + 3.
        };
        let avail_cols = (right_w / cw).floor().max(1.) as usize;
        let ccx_count = a.snapshot.ccx_summary.len().max(1);
        let cores_per_ccx = a.snapshot.smt_pairs.len().div_ceil(ccx_count).max(1);
        let full_need = 6 + cores_per_ccx * 32 + cores_per_ccx.saturating_sub(1);
        let med_need = 6 + cores_per_ccx * 30 + cores_per_ccx.saturating_sub(1);
        let density = if avail_cols >= full_need {
            2u8 // Full
        } else if avail_cols >= med_need {
            1u8 // Medium
        } else {
            0u8 // Compact
        };
        let sib_w: usize = match density {
            2 => 9,
            1 => 8,
            _ => 4,
        };
        let col_gap: usize = if density == 2
            && avail_cols >= 6 + cores_per_ccx * 32 + cores_per_ccx.saturating_sub(1) * 2
            || density == 0
                && avail_cols >= 6 + cores_per_ccx * 20 + cores_per_ccx.saturating_sub(1) * 2
        {
            2
        } else {
            1
        };

        // Header row with active scope lock pill + clickable [ALL] reset.
        let mut hx = right_x + 8.;
        self.text_styled(
            hx,
            right_y0,
            16. * cw + 6.,
            "CCX / SMT Strip",
            T::FG_BRIGHT,
            true,
        );
        hx += 16. * cw + 8.;
        if let Some(badge) = a.core_scope.short_badge() {
            let lock_txt = format!(" LOCK:{badge} ");
            let lock_w = lock_txt.chars().count() as f32 * cw + 4.;
            self.fill(Box2(hx, right_y0 + 1., lock_w, 17.), T::BG_SELECT);
            self.text_styled(hx, right_y0, lock_w, lock_txt, T::CYAN, true);
            hx += lock_w + cw;

            let all_txt = "[ALL]";
            let all_w = all_txt.chars().count() as f32 * cw + 12.;
            self.fill(Box2(hx, right_y0 + 1., all_w, 17.), T::BG_ROW_HI);
            self.text_styled(hx + 6., right_y0, all_w - 6., all_txt, T::FG_BRIGHT, true);
            self.hit(
                Box2(hx, right_y0, all_w, 19.),
                Action::Scope(CoreScopeFilter::All),
                "0  All CPUs",
            );
            hx += all_w + cw;
            if hx + 8. * cw < right_x + right_w {
                self.text(hx, right_y0, right_x + right_w - hx, "0 clear", T::FG_DIM);
            }
        } else {
            let hint = if avail_cols >= 66 {
                "click CCX/P#/C## │ [/] Core {/} CPU"
            } else {
                "click P#/C## │ [/] {/}"
            };
            let rem = (right_x + right_w - hx - 4.).max(0.);
            if rem > 8. {
                self.text(hx, right_y0, rem, hint, T::FG_DIM);
            }
        }

        let mut right_y = right_y0 + 20.;
        if a.snapshot.smt_pairs.is_empty() {
            self.text(
                right_x + 8.,
                right_y,
                right_w - 12.,
                "SMT sibling counters N/A",
                T::FG_DIM,
            );
            right_y += 20.;
        } else {
            let fmt_sib =
                |ipc: Option<f64>, c0: Option<f64>, right_align: bool| -> (String, Color) {
                    let (raw, color) = if c0.is_some_and(|v| v.is_finite() && v < SMT_IDLE_C0_PCT) {
                        (
                            if density == 0 { "-" } else { "idle" }.to_string(),
                            T::FG_MUTED,
                        )
                    } else {
                        let ipc_s = fmt_opt(ipc, if density == 2 { 2 } else { 1 }, "");
                        let c = if ipc.is_some_and(|v| v >= 1.25) {
                            T::GREEN
                        } else {
                            T::FG
                        };
                        if density == 0 {
                            (ipc_s, c)
                        } else {
                            let c0_s = c0
                                .filter(|x| x.is_finite() && *x >= 0.0)
                                .map_or_else(|| "?".to_string(), |x| format!("{x:.0}%"));
                            (format!("{ipc_s}({c0_s})"), c)
                        }
                    };
                    let aligned = if right_align {
                        format!("{raw:>sib_w$}")
                    } else {
                        format!("{raw:<sib_w$}")
                    };
                    (aligned, color)
                };

            let max_pair_chars = 3 + 4 + sib_w + if density == 0 { 1 } else { 3 } + sib_w + 4;
            let gap_px = col_gap as f32 * cw;
            let row_pairs = cores_per_ccx;
            let pair_budget = right_w - 8. - 5.5 * cw;
            let cell_px = (max_pair_chars as f32 * cw)
                .min((pair_budget - gap_px * row_pairs.saturating_sub(1) as f32) / row_pairs as f32)
                .max(10. * cw);
            let compact_step = cell_px < max_pair_chars as f32 * cw - 0.5;

            for ccx_idx in 0..ccx_count {
                let start = ccx_idx * cores_per_ccx;
                if start >= a.snapshot.smt_pairs.len() {
                    break;
                }
                let end = (start + cores_per_ccx).min(a.snapshot.smt_pairs.len());
                let ccx_id = a
                    .snapshot
                    .ccx_summary
                    .get(ccx_idx)
                    .map_or(ccx_idx, |c| c.ccx_id);
                let ccx_sel = a.core_scope == CoreScopeFilter::Ccx(ccx_id);
                let tag = format!("CCX{ccx_id}");
                let tag_w = 5. * cw + 4.;
                let mut cx = right_x + 6.;
                if ccx_sel {
                    self.fill(Box2(cx - 2., right_y, tag_w, 20.), T::BG_SELECT);
                }
                self.text_styled(
                    cx,
                    right_y + 1.,
                    tag_w,
                    tag.clone(),
                    if ccx_sel { T::CYAN } else { T::FG_DIM },
                    ccx_sel,
                );
                self.hit(
                    Box2(cx - 2., right_y, tag_w, 20.),
                    Action::Scope(CoreScopeFilter::Ccx(ccx_id)),
                    format!("Scope {tag}"),
                );
                cx += tag_w;

                for (col_idx, pair) in a.snapshot.smt_pairs[start..end].iter().enumerate() {
                    if col_idx > 0 {
                        cx += gap_px;
                    }
                    let p_scope = CoreScopeFilter::PhysicalCore {
                        core_index: pair.core_index,
                        cpu_a: pair.cpu_a,
                        cpu_b: pair.cpu_b,
                    };
                    let p_sel = a.core_scope == p_scope;
                    let a_sel = a.core_scope == CoreScopeFilter::LogicalCpu(pair.cpu_a);
                    let b_sel = a.core_scope == CoreScopeFilter::LogicalCpu(pair.cpu_b);

                    let p_txt = format!("P{:<2}", pair.core_index);
                    let sep_txt = match (density == 0 || compact_step, pair.state) {
                        (true, SmtPairState::BothActive) => "⇄",
                        (true, _) => "│",
                        (false, SmtPairState::BothActive) => " ⇄ ",
                        (false, _) => " │ ",
                    };
                    let (sa, ca) = fmt_sib(pair.ipc_a, pair.c0_a, true);
                    let (sb, cb) = fmt_sib(pair.ipc_b, pair.c0_b, false);

                    let px_w = (p_txt.chars().count() as f32 * cw).min(cell_px * 0.25);
                    let sep_w = sep_txt.chars().count() as f32 * cw;
                    let sib_total = if compact_step {
                        ((cell_px - px_w - sep_w) / 2.).max(20.)
                    } else {
                        (4 + sib_w) as f32 * cw
                    };
                    if cx + px_w + sib_total * 2. + sep_w > right_x + right_w + 1. {
                        break;
                    }

                    // Physical core label
                    if p_sel {
                        self.fill(Box2(cx, right_y, px_w, 20.), T::BG_SELECT);
                    }
                    self.text_styled(
                        cx,
                        right_y + 1.,
                        px_w + 2.,
                        p_txt,
                        if p_sel { T::CYAN } else { T::FG_BRIGHT },
                        true,
                    );
                    self.hit(
                        Box2(cx, right_y, px_w, 20.),
                        Action::Scope(p_scope),
                        format!(
                            "P{} (C{:02}/C{:02})",
                            pair.core_index, pair.cpu_a, pair.cpu_b
                        ),
                    );
                    cx += px_w;

                    // Left logical CPU sibling
                    if p_sel || a_sel {
                        self.fill(Box2(cx, right_y, sib_total, 20.), T::BG_SELECT);
                    }
                    let ca_lbl = format!("C{:02}", pair.cpu_a);
                    let ca_w = 3.5 * cw;
                    if compact_step {
                        let txt = format!("{ca_lbl} {}", sa.trim());
                        self.text_styled(
                            cx,
                            right_y + 1.,
                            sib_total,
                            txt,
                            if a_sel { T::CYAN } else { ca },
                            a_sel,
                        );
                    } else {
                        self.text_styled(
                            cx,
                            right_y + 1.,
                            ca_w,
                            ca_lbl,
                            if a_sel { T::CYAN } else { T::FG_DIM },
                            a_sel,
                        );
                        self.text_styled(
                            cx + ca_w,
                            right_y + 1.,
                            sib_total - ca_w + 2.,
                            sa.clone(),
                            ca,
                            false,
                        );
                    }
                    self.hit(
                        Box2(cx, right_y, sib_total, 20.),
                        Action::Scope(CoreScopeFilter::LogicalCpu(pair.cpu_a)),
                        format!("C{:02}  {}", pair.cpu_a, sa.trim()),
                    );
                    if let Some(c0) = pair.c0_a.filter(|v| v.is_finite() && *v >= 0.0) {
                        let mb = Box2(cx + 2., right_y + 18., (sib_total - 4.).max(0.), 2.);
                        self.fill(mb, Color::Rgb(0x1b, 0x20, 0x2a));
                        self.fill(
                            Box2(mb.0, mb.1, mb.2 * (c0 / 100.).clamp(0., 1.) as f32, 2.),
                            if pair.ipc_a.is_some_and(|v| v >= 1.25) {
                                T::GREEN
                            } else {
                                T::CYAN
                            },
                        );
                    }
                    cx += sib_total;

                    // SMT separator
                    if p_sel {
                        self.fill(Box2(cx, right_y, sep_w, 20.), T::BG_SELECT);
                    }
                    let both_active = pair.state == SmtPairState::BothActive;
                    self.text_styled(
                        cx,
                        right_y + 1.,
                        sep_w + 2.,
                        sep_txt,
                        if both_active { T::YELLOW } else { T::FG_MUTED },
                        both_active,
                    );
                    self.hit(
                        Box2(cx, right_y, sep_w, 20.),
                        Action::Scope(p_scope),
                        format!("P{} SMT toggle", pair.core_index),
                    );
                    cx += sep_w;

                    // Right logical CPU sibling
                    if p_sel || b_sel {
                        self.fill(Box2(cx, right_y, sib_total, 20.), T::BG_SELECT);
                    }
                    let cb_lbl = format!("C{:02}", pair.cpu_b);
                    if compact_step {
                        let txt = format!("{} {cb_lbl}", sb.trim());
                        self.text_styled(
                            cx,
                            right_y + 1.,
                            sib_total,
                            txt,
                            if b_sel { T::CYAN } else { cb },
                            b_sel,
                        );
                    } else {
                        let cb_w = 3.5 * cw;
                        self.text_styled(cx, right_y + 1., sib_total - cb_w, sb.clone(), cb, false);
                        self.text_styled(
                            cx + sib_total - cb_w + 2.,
                            right_y + 1.,
                            cb_w,
                            cb_lbl,
                            if b_sel { T::CYAN } else { T::FG_DIM },
                            b_sel,
                        );
                    }
                    self.hit(
                        Box2(cx, right_y, sib_total, 20.),
                        Action::Scope(CoreScopeFilter::LogicalCpu(pair.cpu_b)),
                        format!("C{:02}  {}", pair.cpu_b, sb.trim()),
                    );
                    if let Some(c0) = pair.c0_b.filter(|v| v.is_finite() && *v >= 0.0) {
                        let mb = Box2(cx + 2., right_y + 18., (sib_total - 4.).max(0.), 2.);
                        self.fill(mb, Color::Rgb(0x1b, 0x20, 0x2a));
                        self.fill(
                            Box2(mb.0, mb.1, mb.2 * (c0 / 100.).clamp(0., 1.) as f32, 2.),
                            if pair.ipc_b.is_some_and(|v| v >= 1.25) {
                                T::GREEN
                            } else {
                                T::CYAN
                            },
                        );
                    }
                    cx += sib_total;
                }
                right_y += 20.;
            }
        }

        let bottom = if split { left_y.max(right_y) } else { right_y } + 1.;
        if split {
            self.divider(left_w, y, bottom - y);
        }
        self.rule(bottom);
        bottom + 2.
    }

    fn overview(&mut self, a: &App, y: f32, end: f32) {
        let p = overview::pipeline_rows(a);
        let w = self.w;
        let base = overview::active_baseline_rates(a);
        let stalls = overview::build_stall_rows(a, base.as_ref());
        let extra = overview::overview_extra_rows(a);
        let uarch = overview::build_uarch_rows(a, base.as_ref());
        if let Some(name) = a.overview_detail {
            self.button(
                7.,
                y,
                170.,
                "←  Esc  Back",
                T::CYAN,
                Action::Key(KeyCode::Esc),
            );
            if name == overview::SOURCES_VIEW {
                self.text(
                    170.,
                    y + 2.,
                    w - 180.,
                    "SOURCES         Live            Average           Base         Modeled CPI",
                    T::FG_DIM,
                );
                let items = stalls
                    .iter()
                    .map(|s| (s.name, s.mpki, s.avg_mpki, s.base_mpki, s.cpi, "MPKI"))
                    .chain(p.iter().filter(|r| r.enabled).map(|r| {
                        (
                            r.name,
                            r.live,
                            a.history.overview(r.name).and_then(|b| b.mean()),
                            None,
                            None,
                            "%",
                        )
                    }))
                    .chain(extra.iter().filter(|r| r.enabled).map(|r| {
                        (
                            r.name,
                            r.live,
                            a.history.overview(r.name).and_then(|b| b.mean()),
                            None,
                            None,
                            r.unit,
                        )
                    }))
                    .chain(
                        uarch
                            .iter()
                            .map(|r| (r.name, r.live, r.avg, r.base, r.bound_cpi, r.unit)),
                    )
                    .collect::<Vec<_>>();
                let sel = items
                    .iter()
                    .position(|r| Some(r.0) == a.overview_selected)
                    .unwrap_or(0);
                for (j, i) in self
                    .range(y + 28., end - y - 28., items.len(), sel)
                    .enumerate()
                {
                    let (name, v, avg, b, cpi, unit) = items[i];
                    self.row(
                        y + 28. + 20. * j as f32,
                        format!(
                            "{name:<28} {:>8} {unit:<8} {:>12} {:>14} {:>14}",
                            value(v),
                            value(avg),
                            value(b),
                            value(cpi)
                        ),
                        Action::Metric(name),
                        Some(name) == a.overview_selected,
                    );
                }
                return;
            }
            if a.active_tab == Tab::UPipe {
                if let Some(row) = tab_pipeline::readings(a).iter().find(|r| r.name == name) {
                    self.text(170., y + 2., w - 180., row.note, T::FG);
                    self.pipeline_plot(a, row, y + 26., end);
                    return;
                }
            }
            let (unit, note, baseline) = if let Some(row) = p.iter().find(|r| r.name == name) {
                ("%", row.note, None)
            } else if let Some(row) = extra.iter().find(|r| r.name == name) {
                (row.unit, row.note, None)
            } else if let Some(row) = stalls.iter().find(|r| r.name == name) {
                ("MPKI", row.note.unwrap_or(""), row.base_mpki)
            } else {
                uarch
                    .iter()
                    .find(|r| r.name == name)
                    .map_or(("", "", None), |r| (r.unit, "", r.base))
            };
            self.text(170., y + 2., w - 180., note, T::FG);
            self.plot(
                Box2(0., y + 26., w, end - y - 26.),
                name,
                &[Series(unit, a.history.overview(name), T::CYAN)],
                baseline,
                0.1,
            );
            return;
        }
        if a.no_pmu || a.snapshot.pmu_unavailable_reason.is_some() {
            self.button(
                8.,
                y + 10.,
                w - 16.,
                "Hardware counters inactive    ·    M  Select metric packs",
                T::FG_DIM,
                key('m'),
            );
            self.button(
                8.,
                y + 36.,
                w - 16.,
                "5  Memory     ·    OS counters remain available",
                T::CYAN,
                key('5'),
            );
            return;
        }
        if a.active_tab == Tab::UPipe {
            self.pipeline(a, y, end);
            return;
        }
        let s = &a.snapshot;
        let cpu = &s.core_metrics;
        let avail = end - y;
        let tall = avail >= 460.;
        let chart = (avail - if tall { 358. } else { 248. }).max(52.);
        let baseline = base
            .as_ref()
            .filter(|b| b.available.contains("ipc"))
            .map(|b| b.ipc);
        let split = if p[0].enabled { w / 2. } else { w };
        let ipc_max = a
            .history
            .ipc
            .iter()
            .flatten()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .fold(1.5_f64, f64::max);
        let ipc_max = (ipc_max * 2.0).ceil() / 2.0;
        self.plot_with_bands(
            Box2(0., y, split, chart),
            "IPC",
            &[Series("", Some(&a.history.ipc), T::GREEN)],
            &[],
            PlotOptions {
                baseline,
                floor: 1.5,
                unit_suffix: "",
                axis_decimals: 1,
                fixed_max: Some(ipc_max),
            },
        );
        self.hit(
            Box2(0., y, split, chart),
            Action::Metric(extra[1].name),
            "IPC",
        );
        if p[0].enabled {
            self.divider(split, y, chart);
            self.plot_with_bands(
                Box2(split, y, w - split, chart),
                "FE / BE (% cycles)",
                &[Series(
                    "FE",
                    a.history.overview(p[0].name),
                    pipeline_bars::FE,
                )],
                &[Band {
                    label: "BE",
                    lower: a.history.overview(p[1].name),
                    upper: a.history.overview(p[2].name),
                    fill: rgba_alpha(T::RED, 0.24),
                    stroke: T::RED,
                }],
                PlotOptions {
                    baseline: None,
                    floor: 100.,
                    unit_suffix: "%",
                    axis_decimals: 0,
                    fixed_max: Some(100.),
                },
            );
            self.hit(
                Box2(split, y, w - split, chart),
                Action::Metric(p[0].name),
                p[0].name,
            );
        }
        let mut y = y + chart;
        self.rule(y);

        // KPI summary line matching tab_overview::render_kpis.
        let t = cpu.throughput;
        let rate = |v, valid: bool| {
            if valid {
                chrome::format_rate(v)
            } else {
                "N/A".into()
            }
        };
        let stack = &cpu.cpi_stack;
        let flush_pct = a.slot_budget_display().map_or_else(
            || extra[11].live.map_or("N/A".into(), |v| format!("{v:.1}%")),
            |(_, flush, _, held)| format!("{}{flush:.1}%", if held { "~" } else { "" }),
        );
        let spec_val = p[3]
            .live
            .map_or("N/A".into(), |v| format!("{}{v:.1}%", p[3].prefix));
        let mut kx = 12.;
        let kpi_items: &[(&str, String, Color, bool, Option<&'static str>)] = &[
            (
                "IPC ",
                value(extra[1].live),
                T::GREEN,
                true,
                Some(extra[1].name),
            ),
            (
                "CPI ",
                value(extra[0].live),
                T::CYAN,
                true,
                Some(extra[0].name),
            ),
            (
                "Ret ",
                extra[2]
                    .live
                    .map_or("N/A".into(), |v| format!("{}{v:.1}%", extra[2].prefix)),
                T::GREEN,
                true,
                Some(extra[2].name),
            ),
            (
                "Flush ",
                flush_pct,
                overview::STALL_BR,
                true,
                Some(extra[11].name),
            ),
            (
                "",
                format!("(raw disp {spec_val})"),
                T::FG_DIM,
                false,
                Some(p[3].name),
            ),
        ];
        for (lbl, val, col, bold, metric) in kpi_items {
            let lbl_w = lbl.chars().count() as f32 * self.cw;
            let val_w = val.chars().count() as f32 * self.cw;
            if kx + lbl_w + val_w > w - 12. {
                break;
            }
            if !lbl.is_empty() {
                self.text(kx, y + 3., lbl_w + 4., *lbl, T::FG_DIM);
            }
            self.text_styled(kx + lbl_w, y + 3., val_w + 4., val.clone(), *col, *bold);
            if let Some(m) = metric {
                self.hit(Box2(kx, y + 2., lbl_w + val_w, 19.), Action::Metric(m), *m);
            }
            kx += lbl_w + val_w + self.cw * 2.;
        }
        let tail = format!(
            "Inst/s {}   Cyc/s {}   Active {}%{}",
            rate(t.inst_per_sec, t.inst_per_sec_valid),
            rate(t.cyc_per_sec, t.cyc_per_sec_valid),
            extra[4].live.map_or("N/A".into(), |v| format!("{v:.0}")),
            if s.pmu_held { "   ~ held PMU" } else { "" }
        );
        let tail_w = tail.chars().count() as f32 * self.cw;
        if w - 12. - tail_w > kx {
            self.text(w - 12. - tail_w, y + 3., tail_w + 4., tail, T::FG_DIM);
        }
        y += 23.;

        // Exclusive CPI tiers + opposing PRESSURE header matching tab_overview::render_cpi_stack.
        let mut tiers = [None; 8];
        for row in &stalls {
            if let Some(i) = overview::stack_order(row) {
                tiers[i] = Some(row);
            }
        }
        let sum = |rows: &[_]| {
            rows.iter()
                .flatten()
                .filter_map(|row: &&overview::StallRow| row.cpi)
                .sum::<f64>()
        };
        let has_any = |rows: &[_]| {
            rows.iter()
                .flatten()
                .any(|r: &&overview::StallRow| r.cpi.is_some())
        };
        let fetch_sum = sum(&tiers[..2]);
        let data_sum = sum(&tiers[2..5]);
        let tlb_sum = sum(&tiers[5..7]);
        let br_sum = sum(&tiers[7..8]);
        let total_model = fetch_sum + data_sum + tlb_sum + br_sum;
        let share = |v: f64| {
            if total_model > 0. {
                v / total_model * 100.
            } else {
                0.
            }
        };
        let demand = (fetch_sum + data_sum).max(tlb_sum + br_sum);
        let (gear, clipped) = overview::resolve_tui_gear(a, demand);
        let partial = tiers.iter().flatten().any(|r| r.cpi.is_some()) && !stack.modeled_complete;
        let exc = extra[0]
            .live
            .filter(|_| tiers.iter().flatten().any(|r| r.cpi.is_some()))
            .filter(|act| !partial || total_model - act > 0.005)
            .filter(|_| total_model > 0.)
            .map_or_else(
                || "Exc N/A".to_string(),
                |act| {
                    let pct = ((total_model - act).max(0.) / total_model) * 100.;
                    format!("Exc {}{pct:.0}%", if partial { "≥" } else { "~" })
                },
            );
        let fetch_lbl = if has_any(&tiers[..2]) {
            format!("FETCH {:.0}% ({fetch_sum:.2}c)", share(fetch_sum))
        } else {
            "FETCH N/A".into()
        };
        let data_lbl = if has_any(&tiers[2..5]) {
            format!("DATA {:.0}% ({data_sum:.2}c)", share(data_sum))
        } else {
            "DATA N/A".into()
        };
        let gear_lbl = format!(
            "Gear {gear:.1}c{} (g)",
            if clipped {
                "!"
            } else if a.stall_gear_lock != StallGearLock::Auto {
                " L"
            } else {
                ""
            }
        );
        let mut px = 12.;
        self.text_styled(px, y, 9. * self.cw + 4., "PRESSURE", T::FG_BRIGHT, true);
        px += 9. * self.cw;
        let fw = fetch_lbl.chars().count() as f32 * self.cw;
        self.text(px, y, fw + 4., fetch_lbl, overview::STALL_L2I_MISS);
        px += fw + 1.5 * self.cw;
        let p_note = if partial {
            format!("(partial)  {exc}")
        } else {
            exc
        };
        let nw = p_note.chars().count() as f32 * self.cw;
        self.text(px, y, nw + 4., p_note, T::FG_DIM);

        let gw = gear_lbl.chars().count() as f32 * self.cw + 4.;
        let gx = w - 12. - gw;
        self.text_styled(
            gx,
            y,
            gw + 4.,
            gear_lbl,
            overview::gear_color(gear, clipped),
            false,
        );
        self.hit(
            Box2(gx - 2., y, gw + 4., 18.),
            key('g'),
            "G  Cycle stall gear",
        );
        let dw = data_lbl.chars().count() as f32 * self.cw;
        if gx - 12. - dw > px + nw {
            self.text(gx - 12. - dw, y, dw + 4., data_lbl, overview::STALL_DRAM);
        }
        y += 20.;

        // Opposing CPI stack rails on STALL_TRACK_BG matching TUI colors.
        let edge = 12. + self.cw * 8.;
        let rail = w - 2. * edge;
        let scale = rail / gear.max(demand).max(0.01) as f32;
        for (top, left, right, l, r) in [
            (y, 0..2, 2..5, "Fetch →", "← Data"),
            (y + 18., 5..7, 7..8, "TLB   →", "← Branch"),
        ] {
            self.text(12., top - 1., edge - 12., l, T::FG_DIM);
            self.text(w - edge + 4., top - 1., edge - 5., r, T::FG_DIM);
            self.fill(Box2(edge, top, rail, 16.), overview::STALL_TRACK_BG);
            for (from_right, range) in [(false, left), (true, right)] {
                let mut offset = 0.;
                for i in range.clone() {
                    let index = if from_right {
                        range.end - 1 - (i - range.start)
                    } else {
                        i
                    };
                    let Some(r) = tiers[index] else { continue };
                    let width = r.cpi.unwrap_or(0.).max(0.) as f32 * scale;
                    if width <= 0. {
                        continue;
                    }
                    let x = if from_right {
                        w - edge - offset - width
                    } else {
                        edge + offset
                    };
                    let rect = Box2(x, top, width, 16.);
                    if matches!(index, 1 | 2) {
                        // L2 tiers use lower-height hatched band matching TUI half-block cue.
                        let shade = match r.color {
                            Color::Rgb(cr, cg, cb) => Color::Rgb(cr / 2, cg / 2, cb / 2),
                            c => c,
                        };
                        self.hatch(Box2(x, top + 6., width, 10.), r.color, shade);
                    } else {
                        self.fill(rect, r.color);
                    }
                    if width > r.short.len() as f32 * self.cw + 8. {
                        let name = format!("{} {:.0}%", r.short, share(r.cpi.unwrap_or_default()));
                        let label = if name.len() as f32 * self.cw + 8. < width {
                            name.as_str()
                        } else {
                            r.short
                        };
                        let lw = label.len() as f32 * self.cw;
                        self.text_styled(
                            x + (width - lw) / 2.,
                            top - 1.,
                            lw + 4.,
                            label,
                            if matches!(index, 1 | 2) {
                                T::FG_BRIGHT
                            } else {
                                T::BG
                            },
                            true,
                        );
                    }
                    self.hit(
                        rect,
                        Action::Metric(r.name),
                        format!(
                            "{}   {} CPI    {} MPKI",
                            r.name,
                            value(r.cpi),
                            value(r.mpki)
                        ),
                    );
                    offset += width;
                }
            }
        }
        for (right, ghost, col) in [
            (
                false,
                s.stall_dynamics.fetch_ghost_cpi,
                overview::STALL_GHOST_FETCH,
            ),
            (
                true,
                s.stall_dynamics.data_ghost_cpi,
                overview::STALL_GHOST_DATA,
            ),
        ] {
            if let Some(cpi) = ghost {
                let pos = (cpi as f32 * scale).clamp(0., rail);
                self.fill(
                    Box2(if right { w - edge - pos } else { edge + pos }, y, 2., 16.),
                    col,
                );
            }
        }
        if clipped {
            self.fill(Box2(edge, y + 34., rail, 1.5), T::YELLOW);
        }
        y += 40.;

        // STALLS observed — opposing stall bar matching pipeline_bars::render_opposing_stall_bar.
        self.opposing_stalls(y, &p);
        y += 39.;

        // 6-WIDE SLOTS matching pipeline_bars::render_slot_budget_bar.
        self.slots(a, &p, y);
        y += 58.;

        // Single-row cache-hit strip with proportional L3 Hit / Miss bar in the center.
        self.cache_strip(y, &extra);
        y += 22.;

        if tall {
            // OpCache / Legacy & DR Dem / HWPF full-width split ratio bars.
            let op = uarch
                .iter()
                .find(|r| r.name == "Op-Cache Hit %")
                .and_then(|r| r.live);
            let counters = &s.core_counters;
            let dram_mpki = extra[9].live.map(|_| {
                let m = |id, val| {
                    (counters.has_counter(id)
                        && val >= 0.
                        && counters.inst > 0.
                        && counters
                            .has_counter(zen2top_platform::core::csv_parser::CounterId::Inst))
                    .then(|| val * 1000. / counters.inst)
                };
                (
                    m(
                        zen2top_platform::core::csv_parser::CounterId::DcDemDram,
                        counters.dc_dem_dram,
                    ),
                    m(
                        zen2top_platform::core::csv_parser::CounterId::DcHwpfDram,
                        counters.dc_hwpf_dram,
                    )
                    .zip(m(
                        zen2top_platform::core::csv_parser::CounterId::L2PfDram,
                        counters.l2_pf_dram,
                    ))
                    .map(|(a, b)| a + b),
                )
            });
            let pair_w = (w - 36.) / 2.;
            self.ratio_bar(
                Box2(12., y, pair_w, 17.),
                ("OpCache", "Legacy"),
                op,
                (overview::STALL_L2I, T::BG_ROW_HI),
                None,
                "Op-Cache Hit %",
            );
            self.ratio_bar(
                Box2(24. + pair_w, y, pair_w, 17.),
                ("DR Dem", "HWPF"),
                extra[9].live,
                (overview::STALL_DRAM, T::BLUE),
                dram_mpki,
                extra[9].name,
            );
            y += 24.;

            // BACKEND RESOURCE PRESSURE gauges in mirrored TUI order [3, 1, 4, 2, 0, 5].
            self.text_styled(
                12.,
                y,
                w - 24.,
                if w >= 660. {
                    "BACKEND RESOURCE PRESSURE   % dispatch-stall cycles; overlap"
                } else {
                    "BACKEND RESOURCE PRESSURE"
                },
                T::FG_BRIGHT,
                true,
            );
            y += 20.;
            let queues = &p[overview::PIPELINE_SUMMARY_LEN..];
            if queues.iter().any(|r| r.enabled) {
                let cols = if w >= 520. { 2usize } else { 1usize };
                let col_w = (w - 24. - 10. * (cols - 1) as f32) / cols as f32;
                let ordered = [3usize, 1, 4, 2, 0, 5];
                for (i, &source) in ordered.iter().enumerate() {
                    let Some(row) = queues.get(source) else {
                        continue;
                    };
                    let rx = 12. + (i % cols) as f32 * (col_w + 10.);
                    let ry = y + (i / cols) as f32 * 22.;
                    let bar = Box2(rx, ry, col_w, 17.);
                    let fill_col = match row.live {
                        Some(v) if v >= 45.0 => T::RED,
                        Some(v) if v >= 20.0 => T::ORANGE,
                        Some(v) if v >= 12.0 => T::YELLOW,
                        _ => Color::Rgb(0x48, 0x51, 0x63),
                    };
                    self.fill(bar, overview::STALL_TRACK_BG);
                    let frac = row.live.map_or(0., |v| (v / 100.).clamp(0., 1.) as f32);
                    if frac > 0. {
                        self.fill(Box2(bar.0, bar.1, bar.2 * frac, bar.3), fill_col);
                    }
                    let val_s = row
                        .live
                        .map_or("N/A".into(), |v| format!("{}{v:.1}%", row.prefix));
                    let val_w = val_s.chars().count() as f32 * self.cw;
                    let selected = a.overview_selected == Some(row.name);
                    let lbl = format!("{}{}", if selected { "› " } else { "  " }, row.short);
                    let dark_base = fill_col == Color::Rgb(0x48, 0x51, 0x63);
                    let left_fg = if !dark_base && frac > 0.12 {
                        T::BG
                    } else {
                        T::FG_BRIGHT
                    };
                    let right_fg = if !dark_base && frac >= 0.92 {
                        T::BG
                    } else {
                        T::FG_BRIGHT
                    };
                    self.text_styled(
                        bar.0 + 4.,
                        bar.1 - 1.,
                        (bar.2 - val_w - 14.).max(0.),
                        lbl,
                        left_fg,
                        true,
                    );
                    self.text_styled(
                        bar.0 + bar.2 - val_w - 6.,
                        bar.1 - 1.,
                        val_w + 4.,
                        val_s,
                        right_fg,
                        true,
                    );
                    self.hit(bar, Action::Metric(row.name), row.note);
                }
            } else {
                self.button(7., y, w - 14., "m: enable Backend 6Q", T::FG_DIM, key('m'));
            }
        }
        if let Some(m) = a.overview_selected {
            self.selected = format!(
                "{}   {}",
                m,
                value(a.history.overview(m).and_then(|b| b.latest()))
            );
            self.button(
                7.,
                end - 44.,
                w - 12.,
                &format!("› {}     Enter for history", self.selected),
                T::CYAN,
                Action::Key(KeyCode::Enter),
            );
        }
        let report = &s.advisor;
        let has_verdict = tab_advisor::report_available(report);
        let label = if has_verdict {
            format!("{}   {}", report.verdict_label, report.proof)
        } else {
            "Verdict   -   awaiting sufficient measured evidence".into()
        };
        let accent = if has_verdict {
            if a.advisor_high_count() > 0 {
                T::RED
            } else {
                T::CYAN
            }
        } else {
            T::FG_MUTED
        };
        self.fill(Box2(0., end - 23., w, 23.), T::BG_ELEV);
        self.fill(Box2(0., end - 23., 3., 23.), accent);
        self.button(
            7.,
            end - 22.,
            w - 12.,
            &label,
            if has_verdict { T::FG_BRIGHT } else { T::FG_DIM },
            key('6'),
        );
    }

    fn opposing_stalls(&mut self, y: f32, p: &[overview::PipelineRow]) {
        let w = self.w - 24.;
        let fe = p[0]
            .live
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let lo = p[1]
            .live
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let hi = p[2]
            .live
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let fmt = |row: overview::PipelineRow| {
            row.live
                .map_or("N/A".into(), |v| format!("{}{v:.1}%", row.prefix))
        };
        let top_q = p[overview::PIPELINE_SUMMARY_LEN..]
            .iter()
            .filter_map(|row| row.live.map(|v| (row.short, v)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map_or("N/A".to_string(), |(name, v)| {
                if v == 0.0 {
                    "0.0%".to_string()
                } else {
                    format!("{name} {v:.1}%")
                }
            });

        let mut hx = 12.;
        self.text_styled(
            hx,
            y,
            16. * self.cw + 4.,
            "STALLS observed",
            T::FG_BRIGHT,
            true,
        );
        hx += 16. * self.cw + 6.;
        let fe_s = format!("FE {}", fmt(p[0]));
        let fe_w = fe_s.chars().count() as f32 * self.cw;
        self.text(hx, y, fe_w + 4., fe_s, pipeline_bars::FE);
        hx += fe_w + 2. * self.cw;
        let be_s = format!("BE {} {}", fmt(p[1]), fmt(p[2]));
        let be_w = be_s.chars().count() as f32 * self.cw;
        self.text(hx, y, be_w + 4., be_s, overview::STALL_DRAM);
        hx += be_w + 2. * self.cw;
        let q_s = format!("Top Q: {top_q}   • overlap allowed");
        if hx + 12. * self.cw < self.w - 12. {
            self.text(hx, y, self.w - 12. - hx, q_s, T::FG_DIM);
        }

        let bar = Box2(12., y + 19., w, 16.);
        self.fill(bar, pipeline_bars::TRACK);
        self.outline_box(bar, Color::Rgb(0x22, 0x27, 0x32), 2.);
        let fe_end = fe.map_or(0., |v| bar.2 * v as f32 / 100.);
        let lo_start = bar.2 - lo.map_or(0., |v| bar.2 * v as f32 / 100.);
        let hi_start = (bar.2 - hi.map_or(0., |v| bar.2 * v as f32 / 100.)).min(lo_start);

        if fe_end > 0. {
            let pure_fe_end = fe_end.min(hi_start);
            self.fill(Box2(bar.0, bar.1, pure_fe_end, bar.3), pipeline_bars::FE);
            if fe_end > hi_start {
                let ovl_hi_end = fe_end.min(lo_start);
                self.hatch(
                    Box2(bar.0 + hi_start, bar.1, ovl_hi_end - hi_start, bar.3),
                    pipeline_bars::OVL_HI,
                    pipeline_bars::FE,
                );
                if fe_end > lo_start {
                    self.fill(
                        Box2(bar.0 + lo_start, bar.1, fe_end - lo_start, bar.3),
                        T::MAGENTA,
                    );
                }
            }
        }
        if lo_start > hi_start {
            self.hatch(
                Box2(
                    bar.0 + hi_start.max(fe_end),
                    bar.1,
                    lo_start - hi_start.max(fe_end),
                    bar.3,
                ),
                pipeline_bars::BE_HI,
                T::RED,
            );
        }
        if lo_start < bar.2 {
            let pure_be_start = lo_start.max(fe_end);
            self.fill(
                Box2(bar.0 + pure_be_start, bar.1, bar.2 - pure_be_start, bar.3),
                T::RED,
            );
        }

        // Centered bold inline labels matching TUI opposing bar.
        if let Some(fe_v) = fe {
            let seg = fe_end.min(hi_start);
            let lbl = format!("FE {fe_v:.0}%");
            let lw = lbl.len() as f32 * self.cw;
            if lw + 6. <= seg {
                self.text_styled(
                    bar.0 + (seg - lw) / 2.,
                    bar.1 - 1.,
                    lw + 4.,
                    lbl,
                    pipeline_bars::TRACK,
                    true,
                );
            }
            if let Some(lo_v) = lo {
                let ovl = (fe_v + lo_v - 100.).max(0.);
                if ovl > 0. {
                    let oseg = fe_end - lo_start;
                    let olbl = format!("OVL {ovl:.0}%");
                    let olw = olbl.len() as f32 * self.cw;
                    if olw + 6. <= oseg {
                        self.text_styled(
                            bar.0 + lo_start + (oseg - olw) / 2.,
                            bar.1 - 1.,
                            olw + 4.,
                            olbl,
                            T::FG_BRIGHT,
                            true,
                        );
                    }
                }
            }
        }
        if let Some(lo_v) = lo {
            let bstart = lo_start.max(fe_end);
            let bseg = bar.2 - bstart;
            let lbl = format!("BE {lo_v:.0}%");
            let lw = lbl.len() as f32 * self.cw;
            if lw + 6. <= bseg {
                self.text_styled(
                    bar.0 + bstart + (bseg - lw) / 2.,
                    bar.1 - 1.,
                    lw + 4.,
                    lbl,
                    pipeline_bars::TRACK,
                    true,
                );
            }
        }

        // Clickable regions for FE, BE lower, and BE upper band.
        if p[0].enabled {
            let hit_w = fe_end.max(bar.2 * 0.35);
            self.hit(
                Box2(bar.0, bar.1, hit_w, bar.3),
                Action::Metric(p[0].name),
                p[0].note,
            );
        }
        if p[2].enabled && hi_start < lo_start {
            self.hit(
                Box2(bar.0 + hi_start, bar.1, lo_start - hi_start, bar.3),
                Action::Metric(p[2].name),
                p[2].note,
            );
        }
        if p[1].enabled {
            let start = lo_start.min(bar.2 * 0.65);
            self.hit(
                Box2(bar.0 + start, bar.1, bar.2 - start, bar.3),
                Action::Metric(p[1].name),
                p[1].note,
            );
        }
    }

    fn cache_strip(&mut self, y: f32, extra: &[overview::ExtraRow]) {
        let fmt = |name: &str, val: Option<f64>, prec: usize| {
            val.map_or_else(|| format!("{name} N/A"), |v| format!("{name} {v:.prec$}%"))
        };
        let l_txt = fmt("L2i Hit", extra[5].live, 0);
        let r1_txt = fmt("L2d Hit", extra[7].live, 0);
        let r2_txt = fmt("L1d Hit", extra[8].live, 1);
        let lw = l_txt.chars().count() as f32 * self.cw + 12.;
        let r1w = r1_txt.chars().count() as f32 * self.cw + 12.;
        let r2w = r2_txt.chars().count() as f32 * self.cw + 8.;
        let mid_x = 12. + lw;
        let mid_w = (self.w - 12. - r1w - r2w - mid_x).max(0.);
        self.text(12., y, lw, l_txt, T::FG_DIM);
        self.hit(
            Box2(12., y, lw, 17.),
            Action::Metric(extra[5].name),
            extra[5].note,
        );
        if mid_w > 110. {
            self.ratio_bar(
                Box2(mid_x, y, mid_w, 16.),
                ("L3 Hit", "Miss"),
                extra[6].live,
                (overview::STALL_L2I_MISS, overview::STALL_DRAM),
                None,
                extra[6].name,
            );
        } else {
            let txt = fmt("L3 Hit", extra[6].live, 1);
            self.text(mid_x, y, mid_w, txt, T::FG_DIM);
        }
        let rx1 = self.w - 12. - r1w - r2w;
        self.text(rx1 + 8., y, r1w, r1_txt, T::FG_DIM);
        self.hit(
            Box2(rx1, y, r1w, 17.),
            Action::Metric(extra[7].name),
            extra[7].note,
        );
        let rx2 = self.w - 12. - r2w;
        self.text(rx2 + 4., y, r2w, r2_txt, T::FG_DIM);
        self.hit(
            Box2(rx2, y, r2w, 17.),
            Action::Metric(extra[8].name),
            extra[8].note,
        );
    }

    fn ratio_bar(
        &mut self,
        bar: Box2,
        labels: (&str, &str),
        value: Option<f64>,
        colors: (Color, Color),
        mpki: Option<(Option<f64>, Option<f64>)>,
        metric: &'static str,
    ) {
        let valid = value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        self.fill(bar, overview::STALL_TRACK_BG);
        if let Some(v) = valid {
            let split = bar.2 * v as f32 / 100.;
            self.fill(Box2(bar.0, bar.1, split, bar.3), colors.0);
            let right_rect = Box2(bar.0 + split, bar.1, bar.2 - split, bar.3);
            if colors.1 == T::BLUE {
                self.hatch(right_rect, overview::STALL_TRACK_BG, T::BLUE);
            } else {
                self.fill(right_rect, colors.1);
            }
        }
        let prec = usize::from(labels.0 == "L3 Hit");
        let l = valid.map_or("N/A".to_string(), |v| format!("{v:.prec$}%"));
        let r = valid.map_or("N/A".to_string(), |v| format!("{:.prec$}%", 100. - v));
        let mut left = format!("{} {l}", labels.0);
        let mut right = format!("{} {r}", labels.1);
        if let Some((Some(a), Some(b))) = mpki {
            let l2 = format!("{left} ({a:.1}/k)");
            let r2 = format!("{right} ({b:.1}/k)");
            if (l2.len() + r2.len() + 2) as f32 * self.cw < bar.2 {
                left = l2;
                right = r2;
            }
        }
        let lw = left.chars().count() as f32 * self.cw;
        let rw = right.chars().count() as f32 * self.cw;
        let split_frac = valid.map_or(0., |v| v / 100.);
        let dark_left = split_frac > 0.08 && colors.0 != T::BG_ROW_HI;
        let dark_right = split_frac < 0.92 && colors.1 != T::BG_ROW_HI && colors.1 != T::BLUE;
        self.text_styled(
            bar.0 + 4.,
            bar.1 - 1.,
            lw + 4.,
            left.clone(),
            if dark_left { T::BG } else { T::FG_BRIGHT },
            true,
        );
        if lw + rw + 18. < bar.2 {
            self.text_styled(
                bar.0 + bar.2 - rw - 4.,
                bar.1 - 1.,
                rw + 4.,
                right.clone(),
                if dark_right { T::BG } else { T::FG_BRIGHT },
                true,
            );
        }
        self.hit(bar, Action::Metric(metric), format!("{left}   {right}"));
    }

    fn slots(&mut self, a: &App, p: &[overview::PipelineRow], y: f32) {
        let w = self.w - 24.;
        if let Some((ret, flush, unused, held)) = a.slot_budget_display() {
            let prefix = if held { "~" } else { "" };
            let mut hx = 12.;
            self.text_styled(
                hx,
                y,
                13. * self.cw + 4.,
                "6-WIDE SLOTS",
                T::FG_BRIGHT,
                true,
            );
            hx += 13. * self.cw + 6.;
            let r_s = format!("Ret {prefix}{ret:.1}%");
            let r_w = r_s.chars().count() as f32 * self.cw;
            self.text(hx, y, r_w + 4., r_s, T::GREEN);
            hx += r_w + 2. * self.cw;
            let f_s = format!("Flush {prefix}{flush:.1}%");
            let f_w = f_s.chars().count() as f32 * self.cw;
            self.text(hx, y, f_w + 4., f_s, overview::STALL_BR);
            hx += f_w + 2. * self.cw;
            let u_s = format!("Undispatched {prefix}{unused:.1}%   │ 55% guide");
            if hx + 14. * self.cw < self.w - 12. {
                self.text(hx, y, self.w - 12. - hx, u_s, T::FG_DIM);
            }

            let bar = Box2(12., y + 19., w, 16.);
            self.fill(bar, T::BG_ELEV);
            self.outline_box(bar, Color::Rgb(0x22, 0x27, 0x32), 2.);
            let ret_w = bar.2 * ret as f32 / 100.;
            let fl_w = bar.2 * flush as f32 / 100.;
            let fl_color = if held {
                pipeline_bars::HELD
            } else {
                T::MAGENTA
            };
            self.fill(Box2(bar.0, bar.1, ret_w, bar.3), T::GREEN);
            self.fill(Box2(bar.0 + ret_w, bar.1, fl_w, bar.3), fl_color);

            // Practical 55% guide marker matching pipeline_bars::render_slot_budget_bar.
            let tick_x = bar.0 + bar.2 * 0.55;
            let tick_col = if tick_x < bar.0 + ret_w {
                pipeline_bars::TRACK
            } else {
                T::GREEN
            };
            self.fill(Box2(tick_x, bar.1, 2., bar.3), tick_col);

            // Centered bold inline labels avoiding the 55% guide tick.
            let ret_lbl = format!("Ret {ret:.1}%");
            let rl_w = ret_lbl.len() as f32 * self.cw;
            if rl_w + 8. <= ret_w {
                let lx = (bar.0 + (ret_w - rl_w) / 2.)
                    .min(tick_x - rl_w - 4.)
                    .max(bar.0 + 3.);
                if lx + rl_w <= bar.0 + ret_w {
                    self.text_styled(
                        lx,
                        bar.1 - 1.,
                        rl_w + 4.,
                        ret_lbl,
                        pipeline_bars::TRACK,
                        true,
                    );
                }
            }
            let fl_lbl = format!("{prefix}Fl {flush:.1}%");
            let fl_short = format!("{prefix}{flush:.0}%");
            let fl_lw = fl_lbl.len() as f32 * self.cw;
            let fs_lw = fl_short.len() as f32 * self.cw;
            if fl_lw + 6. <= fl_w {
                self.text_styled(
                    bar.0 + ret_w + (fl_w - fl_lw) / 2.,
                    bar.1 - 1.,
                    fl_lw + 4.,
                    fl_lbl,
                    pipeline_bars::TRACK,
                    true,
                );
            } else if fs_lw + 4. <= fl_w {
                self.text_styled(
                    bar.0 + ret_w + (fl_w - fs_lw) / 2.,
                    bar.1 - 1.,
                    fs_lw + 4.,
                    fl_short,
                    pipeline_bars::TRACK,
                    true,
                );
            }
            let u_tail_start = ret_w + fl_w;
            let u_tail_w = bar.2 - u_tail_start;
            let u_lbl = format!("Undisp {unused:.1}%");
            let ul_w = u_lbl.len() as f32 * self.cw;
            if ul_w + 10. <= u_tail_w {
                let mut ux = bar.0 + u_tail_start + (u_tail_w - ul_w) / 2.;
                if ux < tick_x + 4. && ux + ul_w > tick_x - 2. {
                    ux = tick_x + 6.;
                }
                if ux + ul_w <= bar.0 + bar.2 - 3. {
                    self.text_styled(ux, bar.1 - 1., ul_w + 4., u_lbl, T::FG_DIM, true);
                }
            }

            if a.active_tab == Tab::Overview {
                let mut hx = bar.0;
                for (n, m) in [
                    (ret, "Retiring"),
                    (flush, "Flushed slots"),
                    (unused, "Undispatched slots"),
                ] {
                    let seg_w = bar.2 * n as f32 / 100.;
                    if seg_w > 0. {
                        self.hit(Box2(hx, bar.1, seg_w, bar.3), Action::Metric(m), m);
                    }
                    hx += seg_w;
                }
            }

            let cue = if held {
                "Held slot budget · awaiting coherent sample"
            } else {
                pipeline_bars::undispatched_cue(Some(ret), Some(unused), p[0].live, p[1].live)
            };
            self.text(
                12.,
                y + 37.,
                w,
                format!(
                    "{cue}   │ Ret {:.2} · Flush {:.2} · Undisp {:.2} ops/cyc",
                    ret * 0.06,
                    flush * 0.06,
                    unused * 0.06
                ),
                T::FG_DIM,
            );
        } else {
            self.button(
                7.,
                y,
                w,
                "Slot budget unavailable   ·   M  Check pipeline, decode and exact retiring packs",
                T::FG_DIM,
                key('m'),
            );
        }
    }

    fn pipeline(&mut self, a: &App, mut y: f32, end: f32) {
        let p = overview::pipeline_rows(a);
        let rows = tab_pipeline::readings(a);
        let enabled = rows.iter().filter(|r| r.enabled).collect::<Vec<_>>();
        let selected = enabled
            .iter()
            .find(|r| r.id == a.pipeline_selected)
            .or(enabled.first());
        let warning = tab_pipeline::mux_warning(&rows);
        self.text_styled(
            12.,
            y + 3.,
            self.w - 24.,
            "TRACK 1 · SLOT BUDGET / 6x cycles",
            T::FG_BRIGHT,
            true,
        );
        y += 18.;
        self.slots(a, &p, y + 2.);
        y += 60.;
        self.rule(y);
        let tx = 12.;
        let track_hdr = "TRACK 2 · STALL CYCLES / cycles";
        self.text_styled(tx, y + 5., 34. * self.cw, track_hdr, T::FG_BRIGHT, true);
        let note_x = tx + track_hdr.chars().count() as f32 * self.cw + 16.;
        if warning {
            self.text_styled(
                note_x,
                y + 5.,
                (self.w - note_x - 12.).max(0.),
                "Warning: 6Q exceeds BE hi (mux/scope mismatch)",
                T::YELLOW,
                false,
            );
        } else {
            self.text(
                note_x,
                y + 5.,
                (self.w - note_x - 12.).max(0.),
                "Independent rates, BE range = shaded band (overlap possible)",
                T::FG_DIM,
            );
        }
        y += 24.;
        // Percentage ruler aligned directly over the cycle bars.
        let bar_x = 389.;
        let bar_w = (self.w - 405.).max(60.);
        self.h_line(bar_x, y + 12., bar_w, T::BORDER);
        for tick in [0u16, 25, 50, 75, 100] {
            let tx_pos = bar_x + bar_w * (tick as f32 / 100.);
            let lbl = format!("{tick}%");
            let lw = lbl.len() as f32 * self.cw;
            let lx = (tx_pos - lw * 0.5).clamp(bar_x, bar_x + bar_w - lw);
            self.text_small(lx, y - 2., lw + 4., lbl, T::FG_DIM, gpui::TextAlign::Left);
            self.fill(Box2(tx_pos, y + 10., 1., 4.), T::BORDER);
        }
        y += 18.;
        let step = ((end - y - 160.) / enabled.len().max(1) as f32).clamp(22., 32.);
        for r in &enabled {
            let rect = Box2(5., y, self.w - 10., step);
            let is_sel = selected.is_some_and(|s| s.id == r.id);
            if is_sel {
                self.fill(rect, T::BG_SELECT);
                self.fill(Box2(5., y, 2.5, step), T::CYAN);
                self.selected = format!("{} {}", r.name, tab_pipeline::format_reading(**r));
            }
            let bar_color = if r.id == 0 {
                pipeline_bars::FE
            } else if r.id == tab_pipeline::BE_ID {
                T::RED
            } else {
                match r.value {
                    Some(v) if v >= 45. => T::RED,
                    Some(v) if v >= 20. => T::ORANGE,
                    Some(v) if v >= 12. => T::YELLOW,
                    _ => Color::Rgb(0x48, 0x51, 0x63),
                }
            };
            let reading_txt = tab_pipeline::format_reading(**r).replace('–', "-");
            self.text_styled(
                14.,
                y + 3.,
                230.,
                r.short,
                if is_sel { T::FG_BRIGHT } else { T::FG },
                is_sel,
            );
            self.text_styled(248., y + 3., 130., reading_txt.clone(), bar_color, true);
            let bar = Box2(bar_x, y + (step - 13.) * 0.5, bar_w, 13.);
            self.fill(bar, pipeline_bars::TRACK);
            self.outline_box(bar, Color::Rgb(0x22, 0x27, 0x32), 2.);
            if let Some(hi) = r.upper.filter(|u| r.value.is_none_or(|lo| *u >= lo)) {
                let lo_w = r
                    .value
                    .map_or(0., |lo| bar.2 * (lo / 100.).clamp(0., 1.) as f32);
                let hi_w = bar.2 * (hi / 100.).clamp(0., 1.) as f32;
                if hi_w > lo_w {
                    self.hatch(
                        Box2(bar.0 + lo_w, bar.1, hi_w - lo_w, bar.3),
                        pipeline_bars::BE_HI,
                        T::RED,
                    );
                }
            }
            if let Some(v) = r.value {
                self.fill(
                    Box2(bar.0, bar.1, bar.2 * (v / 100.).clamp(0., 1.) as f32, bar.3),
                    bar_color,
                );
            }
            self.hit(
                rect,
                Action::Pipeline(r.id),
                format!("{}   {}    {}", r.name, reading_txt, r.note),
            );
            y += step;
        }
        if let Some(row) = selected {
            self.text(
                12.,
                y + 3.,
                self.w - 24.,
                row.note.replace("hatched", "shaded"),
                T::FG_DIM,
            );
            y += 24.;
            self.rule(y);
            self.pipeline_plot(a, row, y, end);
        } else {
            self.button(
                7.,
                y,
                self.w - 14.,
                "M   Enable Pipeline Stalls or Backend 6Q",
                T::YELLOW,
                key('m'),
            );
        }
    }

    fn pipeline_plot(&mut self, a: &App, row: &tab_pipeline::Reading, y: f32, end: f32) {
        let color = if row.id == 0 {
            pipeline_bars::FE
        } else {
            row.color
        };
        if row.id == tab_pipeline::BE_ID {
            self.plot_with_bands(
                Box2(0., y, self.w, end - y),
                row.name,
                &[],
                &[Band {
                    label: "BE",
                    lower: a.history.overview(row.name),
                    upper: a.history.overview("Backend token stalls (upper)"),
                    fill: rgba_alpha(T::RED, 0.24),
                    stroke: T::RED,
                }],
                PlotOptions {
                    baseline: None,
                    floor: 100.,
                    unit_suffix: "%",
                    axis_decimals: 0,
                    fixed_max: Some(100.),
                },
            );
        } else {
            self.plot_with_bands(
                Box2(0., y, self.w, end - y),
                row.name,
                &[Series("%", a.history.overview(row.name), color)],
                &[],
                PlotOptions {
                    baseline: None,
                    floor: 100.,
                    unit_suffix: "%",
                    axis_decimals: 0,
                    fixed_max: Some(100.),
                },
            );
        }
    }
}
