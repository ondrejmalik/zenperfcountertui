use super::*;
use tab_profiler::{self as prof, ProfilerDomain, ProfilerFocus, ProfilerLayout};

impl Scene {
    pub(super) fn cache(&mut self, a: &App, y: f32, end: f32) {
        if a.no_pmu || a.pack_plan.is_none() || a.snapshot.pmu_unavailable_reason.is_some() {
            self.button(
                8.,
                y + 10.,
                self.w - 16.,
                "Cache counters inactive    ·    M  Select metric packs",
                T::FG_DIM,
                key('m'),
            );
            return;
        }
        let base = tab_cache::active_baseline_rates(a);
        let d = tab_cache::CacheFlowData::from_app(a, base.as_ref());
        let w = self.w;
        let mut columns = [Vec::new(), Vec::new(), Vec::new()];
        let mut add = |col: usize,
                       label: &str,
                       v: Option<f64>,
                       unit: &str,
                       baseline: Option<f64>,
                       cpi: Option<f64>| {
            let delta = match (v, baseline) {
                (Some(v), Some(b)) if b > 0. => format!(" {:+.1}%", 100. * (v / b - 1.)),
                _ => String::new(),
            };
            let cost = cpi
                .filter(|_| d.show_cpi)
                .map_or(String::new(), |v| format!(" {v:.3} CPI"));
            columns[col].push((
                label.to_owned(),
                format!("{} {unit}{delta}{cost}", value(v)),
                if unit == "%" { v } else { None },
            ));
        };
        if d.has_l1l2_ic {
            add(0, "L1i miss", d.l1i_mpki, "MPKI", d.base_l1i, d.cpi_fetch);
            add(0, "L2i hit", d.l2i_hit_pct, "%", None, d.cpi_l2i_hit);
            add(0, "Fetch → L3+", d.l2i_to_l3, "MPKI", None, d.cpi_l2i_miss);
        }
        if d.has_l1l2_dc {
            add(0, "L1d hit", d.l1d_hit_pct, "%", None, None);
            add(0, "L1d miss", d.l1d_mpki, "MPKI", d.base_l1d, d.cpi_data);
            add(0, "L2d hit", d.l2d_hit_pct, "%", None, d.cpi_l2d_hit);
            add(0, "Data → L3+", d.l2d_to_l3, "MPKI", None, None);
        }
        if d.has_l2_hwpf {
            add(0, "L2 prefetch", d.l2pf_tot_mpki, "MPKI", None, None);
            add(1, "L2 PF hit", d.l2pf_l3_hit_pct, "%", None, None);
            add(2, "L2 PF", d.l2pf_dram_mpki, "MPKI", d.base_l2pf_dram, None);
        }
        add(1, "CCX L3 hit", d.l3_hit_pct, "%", None, None);
        add(
            1,
            "CCX miss",
            d.ccx_miss_mpki,
            "MPKI",
            d.base_ccx_miss,
            None,
        );
        add(1, "Latency", d.lat_cyc, "cyc", None, None);
        add(1, "Latency", d.lat_ns, "ns", None, None);
        if d.has_dc_dem {
            add(
                1,
                "Demand",
                d.dc_l3_dem,
                "MPKI",
                d.base_dc_l3,
                d.cpi_dc_l3_dem,
            );
            add(
                2,
                "Demand",
                d.dc_dram_dem,
                "MPKI",
                d.base_dc_dram,
                d.cpi_dc_dram_dem,
            );
        }
        if d.has_dc_hwpf {
            add(1, "HWPF", d.dc_l3_pf, "MPKI", None, None);
            add(2, "HWPF", d.dc_dram_pf, "MPKI", None, None);
        }
        if d.has_dc_dem && d.has_dc_hwpf {
            add(1, "L3 share", d.dc_l3_share_pct, "%", None, None);
            add(2, "Dem share", d.dc_dram_dem_pct, "%", None, None);
        }
        let flow = ((end - y) * 0.56).clamp(195., 340.);
        let edges = [0., w * 0.44, w * 0.76, w];
        for (i, column) in columns.iter().enumerate() {
            let x = edges[i];
            let width = edges[i + 1] - x;
            if i > 0 {
                self.divider(x, y, flow);
            }
            self.text(
                x + 12.,
                y + 7.,
                width - 24.,
                [
                    "L1 / L2     Fetch & data   →",
                    "L3     Unified CCX   →",
                    "DRAM",
                ][i],
                T::FG_BRIGHT,
            );
            let step = ((flow - 33.) / column.len().max(1) as f32).min(35.);
            for (j, (label, v, pct)) in column.iter().enumerate() {
                let top = y + 32. + j as f32 * step;
                let split = (width.min(330.) * 0.4).max(104.);
                self.text(x + 12., top, split - 12., label, T::FG_DIM);
                self.text(
                    x + split,
                    top,
                    width - split - 6.,
                    v,
                    if i == 2 { T::ORANGE } else { T::FG },
                );
                if pct.is_some() && step > 22. {
                    self.meter(Box2(x + 12., top + 19., width - 26., 2.5), *pct, T::CYAN);
                }
                self.hit(
                    Box2(x + 6., top, width - 12., step),
                    Action::Copy,
                    format!("{label}   {v}"),
                );
            }
        }
        self.rule(y + flow);
        self.divider(w / 2., y + flow, end - y - flow);
        let rect = |x| Box2(x, y + flow + 1., w / 2., end - y - flow - 1.);
        self.plot(
            rect(0.),
            "DRAM demand MPKI",
            &[Series("", Some(&a.history.dram_mpki), T::ORANGE)],
            base.as_ref().and_then(|b| b.dem_dram_mpki),
            0.2,
        );
        self.plot(
            rect(w / 2.),
            "L3 latency",
            &[Series("ns", Some(&a.history.l3_lat_ns), T::CYAN)],
            base.as_ref()
                .filter(|b| b.available.contains("l3_lat_ns"))
                .map(|b| b.l3_lat_ns),
            1.,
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
            self.text(
                12.,
                y,
                w - 24.,
                format!(
                    "iTLB L1 miss {}%     dTLB L1 misses hitting L2 {} MPKI",
                    value(tab_tlb::itlb_metrics(a).1),
                    value(tab_tlb::dtlb_metrics(a).1)
                ),
                T::FG,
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
                "Reading module backing and registry settings…",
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
        self.text(
            12.,
            y,
            w - 290.,
            format!(
                "IFEO master {:?}     Elevated {}     Pending {}     Space  Propose change",
                snapshot.master,
                snapshot.elevated,
                state.pending.len()
            ),
            T::FG_BRIGHT,
        );
        self.button(
            w - 260.,
            y,
            235.,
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
        for (j, i) in self
            .range(y, end - y, snapshot.modules.len(), sel)
            .enumerate()
        {
            let m = &snapshot.modules[i];
            let backing = match m.large_page {
                Some(true) => "2 MiB",
                Some(false) => "4 KiB",
                None => "N/A",
            };
            let observation = match m.observation {
                tab_tlb::ModuleObservation::Loaded(_) => "Loaded",
                tab_tlb::ModuleObservation::Unloaded => "Unloaded",
                _ => "Unverified",
            };
            self.row(
                y + j as f32 * 20.,
                format!(
                    "{backing:<9}{:<7}{:<9}{:<6}{:>10.2}    {observation:<16}{} {}",
                    flag(m.configured),
                    flag(m.shared),
                    m.prot.unwrap_or("N/A"),
                    m.size_bytes as f64 / 1048576.,
                    m.name,
                    if m.protected { "(protected)" } else { "" }
                ),
                Action::Module(i),
                sel == i,
            )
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
        self.text(12., y + 6., w / 2. - 20., "OS memory", T::FG_BRIGHT);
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
            let top = y + 28. + 19. * j as f32;
            self.text(12., top, 145., label, T::FG_DIM);
            self.text(
                160.,
                top,
                112.,
                format!("{}{}", value(m), if j < 2 { "%" } else { "" }),
                T::FG,
            );
            if j < 2 {
                self.meter(Box2(270., top + 6., w / 2. - 290., 6.), m, T::CYAN);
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
            self.text(
                12.,
                y + 8.,
                w - 24.,
                "Collecting diagnostic evidence",
                T::FG_BRIGHT,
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
        self.text(
            12.,
            y + 6.,
            w - 24.,
            format!(
                "PRIMARY VERDICT    {}    ·    {} samples",
                d.verdict_label, a.snapshot.pmu_sample_count
            ),
            T::FG_BRIGHT,
        );
        y += 31.;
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
                let line = tab_advisor::finding_row(&arena, f, &d.proof, i == sel);
                self.row(
                    y + j as f32 * 20.,
                    line.to_string(),
                    Action::Select(i),
                    i == sel,
                );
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
            self.text(12.,y,w-24.,format!("FPS {:.1}   P50 {:.2}    P95 {:.2}    P99 {:.2}    P99.9 {:.2} ms    {}    {} correlated spikes",ps.fps,ps.frametime_p50_ms,ps.frametime_p95_ms,ps.frametime_p99_ms,ps.frametime_p999_ms,ps.flip_mode,ps.spike_correlations.len()),T::FG);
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
        self.buttons(
            7.,
            y + 4.,
            &[
                ('s', "S Sort"),
                ('a', "A Affinity"),
                ('R', "Shift+R Revert"),
            ],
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
                    "No threads observed    ·    P  Attach target",
                    T::CYAN,
                    key('p'),
                );
                return;
            }
            self.text(12.,y,w-24.,format!("    TID     CPU%    CtxSw/s   Core   Pri   State / wait          SMT eligible     Name     ·    Sort {:?}",a.thread_sort),T::FG_DIM);
            y += 21.;
            let sel = a.selected_row.min(rows.len() - 1);
            for (j, i) in self.range(y, end - y - 24., rows.len(), sel).enumerate() {
                let r = rows[i];
                let state = threads::state_label(&arena, r);
                self.row(
                    y + j as f32 * 20.,
                    format!(
                        "{:>7} {:>8} {:>10}   {:>4}   {:>3}   {state:<22.22}  {:<17} {}",
                        r.identity.tid,
                        value(r.cpu_pct),
                        value(r.switches_per_sec),
                        r.current_cpu.map_or("-".into(), |c| c.to_string()),
                        r.base_priority,
                        r.smt_eligible
                            .map_or("N/A", |s| if s { "Yes" } else { "No" }),
                        threads::name_label(&arena, r)
                    ),
                    Action::Select(i),
                    i == sel,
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
        self.buttons(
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
        );
        self.text(
            580.,
            y + 6.,
            w - 590.,
            format!(
                "{}{}",
                ui.filter_query,
                if ui.filter_active { "_" } else { "" }
            ),
            T::FG_BRIGHT,
        );
        y += 32.;
        self.rule(y);
        let split = if etw && burst.has_content() {
            y + (end - y) * 0.55
        } else if burst.has_content() {
            y
        } else {
            end - 64.
        };
        if let Some(s) = a.snapshot.profiler.as_ref().filter(|_| etw) {
            self.text(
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
            );
            y += 28.;
            let mut list = |heading: &str, count: usize, row: &dyn Fn(usize) -> String| {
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
                    self.row(
                        y + 21. + j as f32 * 20.,
                        row(i),
                        Action::Etw(i),
                        focus == ProfilerFocus::Etw && i == sel,
                    )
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
                list(
                    if on {
                        "  Total     Self      Samples     Call tree"
                    } else {
                        "  Total     Self   Blocked ms     Call tree"
                    },
                    rows.len(),
                    &|i| {
                        let r = &rows[i];
                        let n = r.node;
                        let glyph = if !r.has_children {
                            "·"
                        } else if r.collapsed {
                            "▸"
                        } else {
                            "▾"
                        };
                        format!(
                            "{:6.1}%  {:6.1}%  {:11.1}     {}{glyph}  {}!{}",
                            n.total_pct,
                            n.self_pct,
                            n.total_value,
                            "  ".repeat(r.depth.min(48)),
                            n.module,
                            n.name
                        )
                    },
                );
            } else if on {
                let rows = prof::filtered_on_cpu_flat(&s.on_cpu_flat, ui.scope, &ui.filter_query);
                list(
                    "  Self     Samples    Tier    Module                  Function",
                    rows.len(),
                    &|i| {
                        let r = rows[i];
                        format!(
                            "{:6.1}%  {:9}    {:<7} {:<23} {}",
                            r.self_pct,
                            r.samples,
                            prof::tier_tag(r.tier),
                            r.module,
                            r.name
                        )
                    },
                );
            } else {
                let rows = prof::filtered_off_cpu_flat(&s.off_cpu_flat, ui.scope, &ui.filter_query);
                list(
                    "  Blocked ms    Wakes    Top waker                Module / function",
                    rows.len(),
                    &|i| {
                        let r = rows[i];
                        format!(
                            "{:12.2}   {:6}    {:<24} {}!{}",
                            r.blocked_ms,
                            r.wakes,
                            r.top_waker.as_deref().unwrap_or("unattributed"),
                            r.module,
                            r.name
                        )
                    },
                );
            }
        } else if !burst.has_content() {
            self.text(12., y + 20., w - 24., "Function profiler", T::FG_BRIGHT);
            self.button(
                7.,
                y + 54.,
                w - 14.,
                "P   Attach a process to inspect on-CPU samples and off-CPU waits",
                T::CYAN,
                key('p'),
            );
            self.text(12.,y+86.,w-24.,"E   Start ETW      V   Flat / call tree      O   On / off CPU      Enter   Expand or collapse",T::FG);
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
            self.text(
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
            );
            y += 21.;
            let rows = &r.hot_functions;
            let sel = burst.selected_row.min(rows.len().saturating_sub(1));
            let scrollbar = self.scroll;
            let first = self.first_row;
            for (j, i) in self.range(y, end - y, rows.len(), sel).enumerate() {
                let f = &rows[i];
                self.row(
                    y + j as f32 * 20.,
                    format!(
                        "{:6.1}%   {:>8}    {:<28}    {}!{}",
                        f.metrics.sample_pct,
                        f.metrics.samples,
                        prof::format_stall_summary(f),
                        f.module,
                        f.function
                    ),
                    Action::Ibs(i),
                    focus == ProfilerFocus::Ibs && sel == i,
                )
            }
            if focus != ProfilerFocus::Ibs {
                self.first_row = first;
                self.scroll = scrollbar;
            }
        }
    }
}
