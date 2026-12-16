use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Level {
    #[default]
    All,
    Error,
    Warning,
    Activity,
}

impl EventKind {
    fn level(self) -> Level {
        match self {
            Self::Failed | Self::Interrupted => Level::Error,
            Self::Unconfirmed | Self::Disconnected | Self::Cancelled => Level::Warning,
            Self::Connected | Self::Started | Self::Finished => Level::Activity,
        }
    }
}

pub(in crate::ui) struct Monitor {
    filter: String,
    level: Level,
    pub(in crate::ui) pin: bool,
    wrap: bool,
    follow: bool,
    copied: Option<Instant>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            filter: String::new(),
            level: Level::All,
            pin: true,
            wrap: true,
            follow: true,
            copied: None,
        }
    }
}

impl Monitor {
    fn accepts(&self, entry: &Entry, query: &str) -> bool {
        (self.level == Level::All || self.level == entry.kind.level())
            && (query.is_empty() || entry.text().to_ascii_lowercase().contains(query))
    }

    pub(in crate::ui) fn panel(&mut self, ui: &mut Ui, log: &mut Activity, window: bool) {
        let r = ui.max_rect();
        let p = ui.painter().clone();
        p.rect_filled(r, 0., INK);
        let (toolbar, bottom) = if r.width() < 780. {
            (64., 25.)
        } else {
            (34., 25.)
        };
        let top = Rect::from_min_size(r.min, vec2(r.width(), 31.));
        p.rect_filled(top, 0., PANEL);
        p.circle_filled(
            top.left_center() + vec2(15., 0.),
            3.,
            if log.connected { GREEN } else { MUTED },
        );
        fit_font(
            &p,
            Rect::from_min_max(top.min + vec2(26., 0.), top.max - vec2(72., 0.)),
            "Log monitor",
            semibold(13.),
            PAPER,
        );
        if r.width() > 410. {
            fit(
                &p,
                Rect::from_min_max(top.min + vec2(126., 0.), top.max - vec2(69., 0.)),
                "Connection and reply events · this session",
                11.,
                MUTED,
            );
        }
        if window {
            let pin = Rect::from_min_size(top.right_top() + vec2(-60., 4.), vec2(50., 24.));
            if ui
                .put(pin, Button::selectable(self.pin, "Pin"))
                .on_hover_text("Keep Log monitor on top")
                .clicked()
            {
                self.pin = !self.pin;
                ui.ctx()
                    .send_viewport_cmd(ViewportCommand::WindowLevel(if self.pin {
                        WindowLevel::AlwaysOnTop
                    } else {
                        WindowLevel::Normal
                    }));
                ui.ctx().request_repaint_of(ViewportId::ROOT);
            }
        }
        let row = Rect::from_min_size(top.left_bottom(), vec2(r.width(), toolbar));
        let mut bar = sub(ui, row.shrink2(vec2(10., 5.)), "filters");
        bar.spacing_mut().item_spacing = vec2(5., 6.);
        bar.spacing_mut().button_padding = vec2(6., 3.);
        bar.style_mut().override_font_id = Some(FontId::proportional(12.));
        bar.horizontal_wrapped(|ui| {
            let field = TextEdit::singleline(&mut self.filter)
                .char_limit(120)
                .hint_text("Filter lines")
                .desired_width((r.width() - 656.).clamp(120., 290.));
            let search = ui.add(field);
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
                search.request_focus();
            }
            for (level, name) in [
                (Level::All, "All"),
                (Level::Error, "Errors"),
                (Level::Warning, "Warnings"),
                (Level::Activity, "Activity"),
            ] {
                let count = log
                    .entries
                    .iter()
                    .filter(|e| e.kind.level() == level)
                    .count();
                let label = if level == Level::All {
                    name.to_owned()
                } else {
                    format!("{name}  {count}")
                };
                if ui.selectable_label(self.level == level, label).clicked() {
                    self.level = level;
                }
            }
            if r.width() < 780. {
                ui.end_row();
            }
            ui.toggle_value(&mut self.wrap, "Wrap");
            if ui
                .add_enabled(!log.entries.is_empty(), Button::new("Copy"))
                .on_hover_text("Copy all lines")
                .clicked()
            {
                ui.ctx().copy_text(log.summary());
                self.copied = Some(Instant::now());
            }
            if ui
                .button("Clear")
                .on_hover_text("Clear this session’s log view")
                .clicked()
            {
                log.entries.clear();
                log.copied = false;
                self.copied = None;
            }
        });
        p.hline(row.x_range(), row.bottom(), (1., EDGE));
        let foot = Rect::from_min_max(r.left_bottom() - vec2(0., bottom), r.max);
        let body = Rect::from_min_max(
            row.left_bottom() + vec2(12., 8.),
            foot.right_top() - vec2(12., 6.),
        );
        let query = self.filter.trim().to_ascii_lowercase();
        let matches = log
            .entries
            .iter()
            .filter(|entry| self.accepts(entry, &query))
            .collect::<Vec<_>>();
        if matches.is_empty() {
            p.text(
                body.center(),
                Align2::CENTER_CENTER,
                if log.entries.is_empty() {
                    "Waiting for events…"
                } else {
                    "No lines match this filter."
                },
                FontId::monospace(12.),
                MUTED,
            );
        } else {
            let mut list = sub(ui, body, "monitor-lines");
            list.spacing_mut().item_spacing.y = 2.;
            let area = ScrollArea::new([!self.wrap, true])
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(&mut list, |ui| {
                    for entry in &matches {
                        let tint = match entry.kind.level() {
                            Level::Error => Color32::from_rgb(245, 145, 138),
                            Level::Warning => Color32::from_rgb(242, 179, 111),
                            _ => SECONDARY,
                        };
                        let text = Label::new(
                            RichText::new(entry.text())
                                .font(FontId::monospace(12.))
                                .color(tint),
                        )
                        .selectable(true);
                        ui.add(if self.wrap {
                            text.wrap()
                        } else {
                            text.extend()
                        });
                    }
                });
            self.follow = area.state.clamped_offset().y + area.inner_rect.height() + 2.
                >= area.content_size.y;
        }
        p.hline(foot.x_range(), foot.top(), (1., EDGE));
        let copied = self
            .copied
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
        let text = format!(
            "{} of {} lines    ·    Auto-scroll {}{}",
            matches.len(),
            log.entries.len(),
            if self.follow { "on" } else { "off" },
            if copied { "    ·    Copied" } else { "" }
        );
        label(&p, foot.left_center() + vec2(12., 0.), &text, 11., MUTED);
        let clock = chrono::Local::now().format("%H:%M:%S");
        let suffix = if foot.width() > 650. {
            format!("Session only · Read-only    {clock}")
        } else {
            clock.to_string()
        };
        p.text(
            foot.right_center() - vec2(12., 0.),
            Align2::RIGHT_CENTER,
            suffix,
            FontId::monospace(11.),
            MUTED,
        );
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toolbar_fits_the_minimum_window_with_a_full_event_buffer() {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut monitor = Monitor::default();
        let mut log = Activity::default();
        log.online(Runtime::Native, false, false);
        for _ in 0..CAPACITY {
            log.record(EventKind::Started);
        }
        for width in [480., 650., 779., 780., 920.] {
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 280.))),
                    ..Default::default()
                },
                |ui| {
                    monitor.panel(ui, &mut log, true);
                    assert!(ui.min_rect().right() <= width + 1.);
                },
            );
            out.textures_delta.clear();
            assert!(out.platform_output.commands.is_empty());
            assert_eq!(log.entries.len(), CAPACITY);
        }
    }

    #[test]
    fn filters_keep_only_fixed_labels_and_do_not_change_history() {
        let monitor = Monitor {
            level: Level::Warning,
            ..Default::default()
        };
        let event = Entry {
            kind: EventKind::Unconfirmed,
            seconds: 16,
        };
        assert!(monitor.accepts(&event, "confirm"));
        assert!(!monitor.accepts(&event, "failed"));
        assert!(!monitor.accepts(
            &Entry {
                kind: EventKind::Failed,
                seconds: 0
            },
            ""
        ));
        assert_eq!(event.text(), "+00:00:16  Reply outcome unconfirmed");
    }
}
