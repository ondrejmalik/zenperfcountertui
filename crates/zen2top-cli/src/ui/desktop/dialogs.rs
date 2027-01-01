use super::*;
use ratatui::text::Line;

impl Scene {
    // Share existing styled help, diagnostics and confirmation text. No terminal
    // buffer or terminal coordinates participate in painting or hit testing.
    pub(super) fn spans(&mut self, line: &Line<'_>, mut x: f32, y: f32, width: f32) {
        let right = x + width;
        let arena = line.spans.len() > 1
            && line
                .spans
                .iter()
                .skip(1)
                .all(|s| matches!(s.content.as_ref(), "█" | "▓" | "░" | "?"));
        for span in &line.spans {
            let text = span.content.as_ref();
            let style = line.style.patch(span.style);
            let fg = style.fg.unwrap_or(T::FG);
            let n = span.width() as f32 * self.cw;
            if style.bg == Some(T::BG_SELECT) {
                self.fill(Box2(x, y, n.min(right - x), 19.), T::BG_SELECT);
            }
            if !text.is_empty() && text.chars().all(|c| matches!(c, '█' | '▓' | '░')) {
                let step = if arena {
                    ((width - 60.) / 32.).min(32.)
                } else {
                    self.cw
                };
                for ch in text.chars() {
                    let cell = Box2(x + 0.5, y + 3., step - 1., 13.);
                    match ch {
                        '█' => self.fill(cell, fg),
                        '▓' => self.hatch(cell, T::BG_ELEV, fg),
                        _ => self.fill(cell, T::BG_ROW_HI),
                    }
                    x += step;
                }
            } else {
                self.text(x, y, right - x, text, fg);
                x += n;
            }
        }
    }

    pub(super) fn processes(&mut self, a: &App, mut y: f32, end: f32, inline: bool) {
        let rows = if inline {
            tab_memory::filtered_processes(a)
        } else {
            modals::filtered_processes(a)
        };
        let sel = if inline {
            Some(a.selected_row.min(rows.len().saturating_sub(1)))
        } else {
            modals::process_selection(a, &rows)
        };
        self.buttons(
            10.,
            y,
            &[('/', "/ Filter"), ('s', "S Sort"), ('d', "D Detach")],
        );
        self.text(
            290.,
            y + 2.,
            self.w - 312.,
            format!(
                "{:?}     {} processes    {}{}",
                a.process_sort,
                rows.len(),
                a.filter_text,
                if a.process_filter_active { "_" } else { "" }
            ),
            T::FG,
        );
        y += 25.;
        self.text(
            12.,
            y,
            self.w - 24.,
            "    PID     CPU %    Working MiB     Executable / path",
            T::FG_DIM,
        );
        y += 21.;
        if rows.is_empty() {
            self.text(
                12.,
                y,
                self.w - 24.,
                if a.processes_ready {
                    "No matching processes"
                } else {
                    "Reading process snapshot…"
                },
                T::FG_DIM,
            );
            return;
        }
        for (j, i) in self
            .range(y, end - y - 24., rows.len(), sel.unwrap_or(0))
            .enumerate()
        {
            let r = rows[i];
            let line = format!(
                "{:>7}  {:>8}   {:>12}     {}    {}",
                r.pid,
                value(r.cpu_basis_points.map(|v| v as f64 / 100.)),
                value(r.working_set_bytes.map(|v| v as f64 / 1048576.)),
                r.name,
                r.exe_path.as_deref().unwrap_or("")
            );
            self.row(
                y + 20. * j as f32,
                line,
                if inline {
                    Action::Select(i)
                } else {
                    Action::Process(r.pid, r.creation_time_100ns)
                },
                sel == Some(i),
            )
        }
        if let Some(i) = sel {
            let r = rows[i];
            self.start_review(Rect::default());
            self.button(
                7.,
                end - 22.,
                self.w - 14.,
                &format!("Enter   Attach PID {}    {}", r.pid, r.name),
                T::CYAN,
                Action::Key(KeyCode::Enter),
            );
            self.finish_review();
        }
    }

    pub(super) fn dialog(&mut self, a: &mut App, m: ModalKind) {
        let w = self.w;
        let h = self.h;
        let area = Rect::new(
            0,
            0,
            ((w - 48.) / self.cw).floor() as u16,
            ((h - 98.) / 20.).floor() as u16,
        );
        let popup = chrome::centered_rect(90, 90, area);
        modals::prepare_eviction_view(area, a);
        let left = (w - popup.width as f32 * self.cw) / 2.;
        let top = (h - popup.height as f32 * 20.) / 2. - 10.;
        let width = w - 2. * left;
        let (title, lines) = match m {
            ModalKind::IfeoConfirm => (
                "Confirm IFEO registry change",
                tab_tlb::confirmation_lines(a),
            ),
            #[cfg(windows)]
            ModalKind::Affinity => {
                use super::super::tab_threads;
                let lines = a
                    .affinity_dialog
                    .as_ref()
                    .map(|d| tab_threads::affinity_lines(d, tab_threads::dialog_current(a, d)))
                    .unwrap_or_default();
                ("Thread affinity", lines)
            }
            ModalKind::ProcessPicker => ("Attach a running process", vec![]),
            _ => modals::dialog_content(a, m, popup),
        };
        let (left, width) = if m == ModalKind::ProcessPicker {
            (0., w)
        } else {
            (left, width)
        };
        self.fill(Box2(0., 0., w, h), T::BG);
        self.fill_rgba(
            Box2(0., 0., w, h),
            rgba_alpha(Color::Rgb(0x09, 0x0b, 0x0f), 0.78),
        );
        self.panel(
            Box2(left, top - 12., width, popup.height as f32 * 20. + 48.),
            T::BG_ELEV,
            Color::Rgb(0x3b, 0x44, 0x56),
            4.,
        );
        self.text_styled(left + 12., top, width - 150., title, T::FG_BRIGHT, true);
        self.h_line(
            left + 1.,
            top + 24.,
            width - 2.,
            Color::Rgb(0x2c, 0x32, 0x3f),
        );
        self.begin_dialog();
        self.button(
            left + width - 115.,
            top,
            110.,
            "Esc  Close",
            T::FG,
            Action::Key(KeyCode::Esc),
        );
        let y = top + 30.;
        let bottom = y + (popup.height.saturating_sub(2)) as f32 * 20.;
        if m == ModalKind::ProcessPicker {
            self.processes(a, y, bottom, false);
            if let Some(message) = &a.status_message {
                self.text(12., bottom + 4., w - 24., message, T::YELLOW);
            }
            return;
        }
        let max = popup.height.saturating_sub(2) as usize;
        let safety = matches!(
            m,
            ModalKind::PmcContention | ModalKind::IfeoConfirm | ModalKind::Affinity
        );
        if safety
            && (lines.len() > max
                || lines.is_empty()
                || lines
                    .iter()
                    .any(|l| l.width() > popup.width.saturating_sub(2) as usize))
        {
            self.text(
                left + 10.,
                y,
                width - 20.,
                "Resize to see the entire confirmation. Esc cancels.",
                T::YELLOW,
            );
            return;
        }
        let mut row = 0;
        let arena = bumpalo::Bump::new();
        for (i, line) in lines.into_iter().enumerate() {
            if row >= max {
                break;
            }
            let hit = match m {
                ModalKind::PackPicker if i >= 4 => Some(Action::Pack(
                    a.selected_row
                        .saturating_add(1)
                        .saturating_sub(max.saturating_sub(4))
                        + i
                        - 4,
                )),
                ModalKind::IntervalPicker if i >= 2 => Some(Action::Interval(
                    modals::interval_visible_range(a, popup.height).1 + i - 2,
                )),
                ModalKind::Affinity if (3..=6).contains(&i) => {
                    Some(key((b'1' + (i - 3) as u8) as char))
                }
                _ => None,
            };
            let pos = y + row as f32 * 20.;
            if let Some(action) = hit {
                self.hit(
                    Box2(left + 4., pos, width - 8., 20.),
                    action,
                    line.to_string(),
                );
            }
            if matches!(m, ModalKind::Help | ModalKind::Baseline)
                && line.width() > popup.width.saturating_sub(2) as usize
            {
                for l in tab_advisor::wrap_line(&arena, line, popup.width.saturating_sub(3)) {
                    if row >= max {
                        break;
                    }
                    self.spans(
                        &l,
                        left + self.cw,
                        y + row as f32 * 20.,
                        width - 2. * self.cw,
                    );
                    row += 1;
                }
            } else {
                self.spans(&line, left + self.cw, pos, width - 2. * self.cw);
                row += 1;
            }
        }
        let x = left + 6.;
        let y = bottom + 4.;
        match m {
            ModalKind::PmcContention => {
                self.buttons(
                    x,
                    y,
                    &[
                        ('n', "Cancel"),
                        ('r', "Retry"),
                        ('w', "No PMU"),
                        ('y', "Select Yes"),
                    ],
                );
                self.button(
                    x + 380.,
                    y,
                    130.,
                    "Enter  Accept",
                    T::YELLOW,
                    Action::Key(KeyCode::Enter),
                );
                self.button(x + 530., y, 74., "Prev", T::CYAN, Action::Key(KeyCode::Up));
                self.button(
                    x + 610.,
                    y,
                    74.,
                    "Next",
                    T::CYAN,
                    Action::Key(KeyCode::Down),
                );
                self.review = Some(area);
            }
            ModalKind::Affinity | ModalKind::IfeoConfirm => {
                self.buttons(x, y, &[('n', "Cancel"), ('y', "Y  Confirm")]);
                if super::super::confirmation_fits(area, a) {
                    self.review = Some(area);
                }
            }
            ModalKind::PackPicker | ModalKind::IntervalPicker => {
                self.button(
                    x,
                    y,
                    160.,
                    "Enter  Apply",
                    T::CYAN,
                    Action::Key(KeyCode::Enter),
                );
                if m == ModalKind::PackPicker {
                    self.button(x + 164., y, 170., "N  Toggle PMU", T::CYAN, key('n'));
                }
            }
            ModalKind::Baseline if !a.baseline_note_editing && a.baseline_path_input.is_none() => {
                self.buttons(
                    x,
                    y,
                    &[
                        ('s', "Pin"),
                        ('t', "15s"),
                        ('3', "30s"),
                        ('x', "Stop"),
                        ('e', "Note"),
                        ('l', "Load"),
                        ('B', "Clear"),
                        ('i', "Rate"),
                        ('c', "Calibrate"),
                        ('r', "Reset"),
                        (' ', "Pause"),
                    ],
                );
            }
            ModalKind::Help => {
                self.buttons(
                    x,
                    y,
                    &[
                        ('1', "Keys"),
                        ('2', "PMCs"),
                        ('3', "Glossary"),
                        ('4', "Config"),
                    ],
                );
            }
            _ => {}
        }
    }
}
