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
        self.text(10., 4., 72., "zen2top", T::FG_BRIGHT);
        let target = match &a.target {
            TargetState::SystemWide => "SYSTEM-WIDE".into(),
            TargetState::Waiting { name } => format!("Waiting · {name}"),
            TargetState::Attached { pid, name } => format!("{name} ({pid})"),
        };
        let plan = chrome::format_plan_top_bar_label(a.pack_plan.as_ref(), a.no_pmu);
        let base = a
            .active_baseline
            .as_ref()
            .map_or("none", |b| b.name.as_str());
        let mismatch = a.active_baseline.as_ref().is_some_and(|b| {
            a.pack_plan
                .as_ref()
                .is_some_and(|p| b.mux_groups != p.mux_groups)
        });
        let target_w = (w * 0.22).min(310.);
        self.button(84., 2., target_w, &target, T::FG_BRIGHT, key('p'));
        let x = 84. + target_w;
        self.button(
            x,
            2.,
            224.,
            &plan,
            if a.no_pmu { T::FG_DIM } else { T::YELLOW },
            key('m'),
        );
        self.text(
            x + 232.,
            4.,
            96.,
            format!("{} GHz", value(a.snapshot.eff_ghz)),
            T::FG_BRIGHT,
        );
        self.button(
            x + 330.,
            2.,
            w - x - 415.,
            &format!("Base  {}{base}", if mismatch { "MUX DIFF  " } else { "" }),
            if mismatch { T::YELLOW } else { T::FG },
            key('b'),
        );
        self.button(
            w - 81.,
            2.,
            80.,
            if a.paused { "PAUSED" } else { "LIVE" },
            if a.paused { T::YELLOW } else { T::GREEN },
            Action::Pause,
        );
        for x in [80., x, x + 226., x + 326.] {
            self.divider(x, 5., 15.)
        }
        let mut left = 5.;
        for tab in Tab::ALL {
            let label = format!("{} {}", tab.number(), tab.label());
            let width = label.chars().count() as f32 * self.cw + if w < 1100. { 12. } else { 22. };
            let active = a.active_tab == tab;
            if active {
                self.fill(Box2(left, 26., width, 25.), T::BG_ROW_HI);
                self.fill(Box2(left + 4., 50., width - 8., 1.5), T::CYAN);
            }
            self.button(
                left,
                27.,
                width,
                &label,
                if active { T::FG_BRIGHT } else { T::FG_DIM },
                key(char::from(b'0' + tab.number())),
            );
            left += width;
        }
        let rate = format!("{} ms", a.interval_ms);
        let smoothing = format!("sm {}", a.smooth_samples);
        let count = format!("#{}", a.snapshot.sample_count);
        let width = |s: &str| s.len() as f32 * self.cw + 15.;
        let (rw, sw, nw) = (width(&rate), width(&smoothing), width(&count));
        let show_count = w - left > rw + sw + nw + 80.;
        let start = w - rw - sw - if show_count { nw } else { 0. };
        self.button(start, 27., rw, &rate, T::FG, key('i'));
        self.button(start + rw, 27., sw, &smoothing, T::FG, key('w'));
        if show_count {
            self.text(w - nw + 4., 29., nw - 4., count, T::FG_DIM);
        }
        let mut scope = a.core_scope.label().to_string();
        let cpu = format!("{scope}   {}", a.cpu_label);
        if cpu.chars().count() as f32 * self.cw + 24. <= start - left {
            scope = cpu;
        }
        self.button(
            left + 4.,
            27.,
            start - left - 6.,
            &scope,
            T::FG_DIM,
            key('c'),
        );
        let mut y = 52.;
        let banner = match a.status_banner() {
            Some(app::StatusBanner::PmcLocked { summary }) => {
                Some((format!("PMCs locked    {summary}    [u] Review"), 'u'))
            }
            Some(app::StatusBanner::BurstActive {
                label,
                remaining_sec,
            }) => Some((format!("{label}    {remaining_sec}s remaining"), '8')),
            Some(app::StatusBanner::WaitingTarget { name }) => {
                Some((format!("Waiting for {name}   ·   Esc to cancel"), 'p'))
            }
            None => a
                .snapshot
                .pmu_unavailable_reason
                .as_ref()
                .map(|message| (format!("PMU unavailable    {message}"), 'm')),
        };
        if let Some((msg, k)) = banner {
            self.button(6., y, w - 12., &msg, T::YELLOW, key(k));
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
        let actions: &[(char, &str)] = match a.active_tab {
            Tab::Overview => &[('s', "S Sources"), ('g', "G Gear")],
            Tab::UPipe => &[('v', "V Overview")],
            Tab::Cache => &[('v', "V CPI overlay")],
            Tab::Memory => &[('v', "V VA map")],
            Tab::Tlb => &[('r', "R Refresh"), ('s', "S Sort")],
            Tab::Advisor => &[('b', "B Baseline")],
            Tab::Threads => &[('s', "S Sort"), ('a', "A Affinity")],
            Tab::Profiler => &[('s', "S Focus"), ('r', "R Clear")],
        };
        self.buttons(
            6.,
            h - 24.,
            &[
                ('p', "P Process"),
                ('m', "M Packs"),
                ('b', "B Base"),
                ('?', "? Help"),
            ],
        );
        self.buttons(365., h - 24., actions);
        self.button(w - 106., h - 24., 102., "Q Quit", T::FG_DIM, key('q'));
        if let Some(msg) = &a.status_message {
            self.fill(Box2(0., h - 48., w, 21.), T::BG_SELECT);
            self.text(12., h - 47., w - 24., msg, T::FG_BRIGHT);
        }
    }

    fn cores(&mut self, a: &App, mut y: f32) -> f32 {
        self.button(
            7.,
            y,
            190.,
            "0  All CPUs",
            T::CYAN,
            Action::Scope(CoreScopeFilter::All),
        );
        self.text(
            205.,
            y + 2.,
            self.w - 210.,
            format!(
                "Scope   {}     ·     C cycles CCX     [ ] physical     {{ }} logical",
                a.core_scope.label()
            ),
            T::FG,
        );
        y += 22.;
        let n = a.snapshot.ccx_summary.len().min(4);
        for (i, c) in a.snapshot.ccx_summary.iter().take(n).enumerate() {
            let width = self.w / n as f32;
            self.button(
                i as f32 * width + 6.,
                y,
                width - 8.,
                &format!(
                    "CCX{}   {}T   IPC {}   C0 {}%   L3 {}%  {} ns   DRAM {} MPKI",
                    c.ccx_id,
                    c.cpu_count,
                    value(c.ipc),
                    value(c.c0_pct),
                    value(c.l3_hit_pct),
                    value(c.l3_lat_ns),
                    value(c.dram_mpki)
                ),
                T::FG_BRIGHT,
                Action::Scope(CoreScopeFilter::Ccx(c.ccx_id)),
            );
        }
        if n > 0 {
            y += 22.;
        }
        let cols = (self.w / 285.).floor().max(1.) as usize;
        let width = self.w / cols as f32;
        let pairs = &a.snapshot.smt_pairs;
        for (i, p) in pairs.iter().take(cols * 3).enumerate() {
            let x = (i % cols) as f32 * width;
            let top = y + (i / cols) as f32 * 21.;
            self.button(
                x,
                top,
                42.,
                &format!("P{}", p.core_index),
                T::CYAN,
                Action::Scope(CoreScopeFilter::PhysicalCore {
                    core_index: p.core_index,
                    cpu_a: p.cpu_a,
                    cpu_b: p.cpu_b,
                }),
            );
            for (j, (cpu, ipc, c0)) in [(p.cpu_a, p.ipc_a, p.c0_a), (p.cpu_b, p.ipc_b, p.c0_b)]
                .into_iter()
                .enumerate()
            {
                let half = (width - 42.) / 2.;
                self.button(
                    x + 42. + j as f32 * half,
                    top,
                    half,
                    &format!(
                        "C{cpu:02} {} {}%",
                        value(ipc),
                        c0.map_or("-".into(), |n| format!("{n:.0}"))
                    ),
                    T::FG,
                    Action::Scope(CoreScopeFilter::LogicalCpu(cpu)),
                );
            }
        }
        y += pairs.len().div_ceil(cols).min(3) as f32 * 21.;
        self.rule(y);
        y + 2.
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
        let tall = avail >= 490.;
        let chart = (avail - if tall { 326. } else { 235. }).max(52.);
        let baseline = base
            .as_ref()
            .filter(|b| b.available.contains("ipc"))
            .map(|b| b.ipc);
        let split = if p[0].enabled { w / 2. } else { w };
        self.plot(
            Box2(0., y, split, chart),
            "IPC",
            &[Series("", Some(&a.history.ipc), T::GREEN)],
            baseline,
            1.5,
        );
        self.hit(
            Box2(0., y, split, chart),
            Action::Metric(extra[1].name),
            "IPC",
        );
        if p[0].enabled {
            self.divider(split, y, chart);
            self.plot(
                Box2(split, y, w - split, chart),
                "Dispatch stalls %",
                &[
                    Series("FE", a.history.overview(p[0].name), T::CYAN),
                    Series("BE ≥", a.history.overview(p[1].name), T::RED),
                    Series("≤", a.history.overview(p[2].name), T::ORANGE),
                ],
                None,
                100.,
            );
            self.hit(
                Box2(split, y, w - split, chart),
                Action::Metric(p[0].name),
                p[0].name,
            );
        }
        let mut y = y + chart;
        self.rule(y);
        let t = cpu.throughput;
        let rate = |v, valid: bool| {
            if valid {
                chrome::format_rate(v)
            } else {
                "N/A".into()
            }
        };
        let stack = &cpu.cpi_stack;
        self.text(
            12.,
            y + 5.,
            w - 24.,
            format!(
                "Inst/s {}    Cyc/s {}    Retiring {}{}%    Active {}%    {}",
                rate(t.inst_per_sec, t.inst_per_sec_valid),
                rate(t.cyc_per_sec, t.cyc_per_sec_valid),
                extra[2].prefix,
                value(extra[2].live),
                value(extra[4].live),
                if s.pmu_held { "~ held PMU" } else { "" }
            ),
            T::FG_BRIGHT,
        );
        y += 27.;
        let model = stack.has_any_valid_tier().then_some(stack.modeled_cpi);
        self.text(
            12.,
            y,
            w - 24.,
            format!(
                "Exclusive CPI     Actual {}    Modeled {} {}    Model excess {}    Gear {}",
                value(extra[0].live),
                value(model),
                if stack.modeled_complete {
                    ""
                } else {
                    "(partial)"
                },
                value(
                    model
                        .filter(|_| stack.actual_cpi_valid && stack.modeled_complete)
                        .map(|_| stack.hidden_ooo_mlp)
                ),
                a.stall_gear_lock.label()
            ),
            T::FG,
        );
        y += 23.;
        // Keep the TUI's exclusive tiers and opposing origins on a common scale.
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
        let demand = sum(&tiers[..5]).max(sum(&tiers[5..]));
        let (gear, clipped) = overview::resolve_tui_gear(a, demand);
        let edge = 12. + self.cw * 8.;
        let rail = w - 2. * edge;
        let scale = rail / gear.max(demand).max(0.01) as f32;
        for (top, left, right, l, r) in [
            (y, 0..2, 2..5, "Fetch →", "← Data"),
            (y + 19., 5..7, 7..8, "TLB   →", "← Branch"),
        ] {
            self.text(12., top - 1., edge - 12., l, T::FG_DIM);
            self.text(w - edge + 2., top - 1., edge - 3., r, T::FG_DIM);
            self.fill(Box2(edge, top, rail, 17.), T::BG_ROW_HI);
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
                    let rect = Box2(x, top, width, 17.);
                    self.fill(rect, r.color);
                    if width > r.short.len() as f32 * self.cw + 10. {
                        let name = format!("{}  {:.3}", r.short, r.cpi.unwrap_or_default());
                        let label = if name.len() as f32 * self.cw + 10. < width {
                            name.as_str()
                        } else {
                            r.short
                        };
                        self.text(x + 4., top - 1., width - 5., label, T::BG);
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
        for (right, ghost) in [
            (false, s.stall_dynamics.fetch_ghost_cpi),
            (true, s.stall_dynamics.data_ghost_cpi),
        ] {
            if let Some(cpi) = ghost {
                let pos = (cpi as f32 * scale).clamp(0., rail);
                self.fill(
                    Box2(if right { w - edge - pos } else { edge + pos }, y, 1., 17.),
                    T::FG_BRIGHT,
                );
            }
        }
        if clipped {
            self.fill(Box2(edge, y + 36., rail, 1.), T::YELLOW);
        }
        y += 41.;
        for (i, r) in p.iter().take(4).enumerate() {
            if !r.enabled {
                continue;
            }
            let width = (w - 24.) / 4.;
            let x = 12. + i as f32 * width;
            self.text(
                x,
                y,
                width - 8.,
                format!("{}  {}{}%", r.short, r.prefix, value(r.live)),
                T::FG,
            );
            self.meter(
                Box2(x, y + 21., width - 13., 5.),
                r.live,
                if i == 0 { T::CYAN } else { T::RED },
            );
            self.hit(Box2(x, y, width - 10., 29.), Action::Metric(r.name), r.note);
        }
        y += 32.;
        self.slots(a, y);
        y += 43.;
        let mut x = 12.;
        for r in extra[5..if tall { 9 } else { 11 }]
            .iter()
            .filter(|r| r.enabled)
        {
            let label = format!("{} {}%", r.name, value(r.live));
            let width = label.len() as f32 * self.cw + 18.;
            if x + width > w {
                break;
            }
            self.text(x, y, width, label, T::FG);
            self.hit(Box2(x, y, width, 18.), Action::Metric(r.name), r.note);
            x += width;
        }
        if tall {
            y += 22.;
            let op = uarch.iter().find(|r| r.name == "Op-Cache Hit %");
            let pair_width = (w - 36.) / 2.;
            for (i, (metric, label, percentage, color)) in [
                (
                    "Op-Cache Hit %",
                    "OpCache / Legacy",
                    op.and_then(|r| r.live),
                    T::CYAN,
                ),
                (
                    extra[9].name,
                    "DRAM demand / HWPF",
                    extra[9].live,
                    T::ORANGE,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(pct) = percentage {
                    let x = 12. + i as f32 * (pair_width + 12.);
                    let text = format!("{label}  {pct:.1} / {:.1}%", 100. - pct);
                    self.text(x, y, pair_width, &text, T::FG);
                    self.meter(
                        Box2(x + 300., y + 6., pair_width - 312., 6.),
                        percentage,
                        color,
                    );
                    self.hit(Box2(x, y, pair_width, 18.), Action::Metric(metric), text);
                }
            }
            y += 25.;
            for (i, r) in p[4..].iter().enumerate().filter(|(_, r)| r.enabled) {
                let width = (w - 24.) / 3.;
                let x = 12. + (i % 3) as f32 * width;
                let top = y + 35. * (i / 3) as f32;
                self.text(
                    x,
                    top,
                    width,
                    format!("{}   {}%", r.short, value(r.live)),
                    T::FG,
                );
                self.meter(Box2(x, top + 21., width - 16., 5.), r.live, T::ORANGE);
                self.hit(
                    Box2(x, top, width - 10., 30.),
                    Action::Metric(r.name),
                    r.note,
                );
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
        let label = if tab_advisor::report_available(report) {
            format!("{}   {}", report.verdict_label, report.proof)
        } else {
            "Verdict   ·   awaiting sufficient measured evidence".into()
        };
        self.button(7., end - 22., w - 12., &label, T::FG_BRIGHT, key('6'));
    }

    fn slots(&mut self, a: &App, y: f32) {
        let w = self.w - 24.;
        if let Some((ret, flush, unused, held)) = a.slot_budget_display() {
            self.text(12.,y,w,format!("6-wide dispatch   {}    Retired {ret:.1}%     Flushed {flush:.1}%     Undispatched {unused:.1}%    {:.2} ops/cycle",if held{"~ held"}else{""},6.*(1.-unused/100.)),T::FG);
            let mut x = 12.;
            for (n, c, m) in [
                (ret, T::GREEN, "Retiring"),
                (flush, T::RED, "Flushed slots"),
                (unused, T::FG_DIM, "Undispatched slots"),
            ] {
                let width = w * n as f32 / 100.;
                self.fill(Box2(x, y + 22., width, 10.), c);
                if a.active_tab == Tab::Overview {
                    self.hit(Box2(x, y + 20., width, 14.), Action::Metric(m), m);
                }
                x += width;
            }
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
        let rows = tab_pipeline::readings(a);
        let enabled = rows.iter().filter(|r| r.enabled).collect::<Vec<_>>();
        let selected = enabled
            .iter()
            .find(|r| r.id == a.pipeline_selected)
            .or(enabled.first());
        self.slots(a, y + 7.);
        y += 52.;
        self.rule(y);
        self.text(12.,y+5.,self.w-24.,"Dispatch stall cycles   ·   Independent rates, ordered by queue pressure    /    shaded range = upper bound",T::FG_DIM);
        y += 29.;
        let step = ((end - y - 160.) / enabled.len().max(1) as f32).clamp(20., 34.);
        for r in &enabled {
            let rect = Box2(5., y, self.w - 10., step);
            if selected.is_some_and(|s| s.id == r.id) {
                self.fill(rect, T::BG_SELECT);
                self.selected = format!("{} {}", r.name, tab_pipeline::format_reading(**r));
            }
            self.text(12., y + 1., 240., r.short, T::FG);
            self.text(
                250.,
                y + 1.,
                135.,
                tab_pipeline::format_reading(**r),
                r.color,
            );
            let bar = Box2(389., y + 5., self.w - 405., 10.);
            self.meter(bar, r.upper, T::FG_MUTED);
            if let Some(v) = r.value {
                self.fill(Box2(bar.0, bar.1, bar.2 * v as f32 / 100., bar.3), r.color)
            }
            self.hit(
                rect,
                Action::Pipeline(r.id),
                format!(
                    "{}   {}    {}",
                    r.name,
                    tab_pipeline::format_reading(**r),
                    r.note
                ),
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
            y += 25.;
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
        let mut traces = vec![Series("%", a.history.overview(row.name), row.color)];
        if row.id == tab_pipeline::BE_ID {
            traces.push(Series(
                "Upper",
                a.history.overview("Backend token stalls (upper)"),
                T::ORANGE,
            ));
        }
        self.plot(Box2(0., y, self.w, end - y), row.name, &traces, None, 100.);
    }
}
