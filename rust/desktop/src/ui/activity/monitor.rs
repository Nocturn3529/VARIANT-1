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
            Self::Failed | Self::Interrupted | Self::ToolFailed | Self::ChatUnavailable => {
                Level::Error
            }
            Self::Unconfirmed
            | Self::Disconnected
            | Self::Cancelled
            | Self::Declined
            | Self::ToolUnconfirmed
            | Self::SettingsRefused
            | Self::ModelRejected
            | Self::SaveWarning => Level::Warning,
            _ => Level::Activity,
        }
    }

    pub(super) fn tint(self) -> Color32 {
        match self.level() {
            Level::Error => Color32::from_rgb(245, 145, 138),
            Level::Warning => Color32::from_rgb(242, 179, 111),
            _ if matches!(self, Self::Connected | Self::Finished | Self::ToolFinished) => GREEN,
            _ => SECONDARY,
        }
    }
}

pub(in crate::ui) struct Monitor {
    filter: String,
    level: Level,
    seen: u64,
    resume: bool,
    wrap: bool,
    follow: bool,
    copied: Option<Instant>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            filter: String::new(),
            level: Level::All,
            seen: 0,
            resume: false,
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

    pub(in crate::ui) fn panel(&mut self, ui: &mut Ui, log: &mut Activity) {
        let r = ui.max_rect();
        let p = ui.painter().clone();
        p.rect_filled(r, 0., INK);
        let (toolbar, bottom) = if r.width() < 780. {
            (64., 25.)
        } else {
            (34., 25.)
        };
        let row = Rect::from_min_size(r.min, vec2(r.width(), toolbar));
        let old_level = self.level;
        let mut changed = false;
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
            changed = search.changed();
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
                self.follow = true;
                self.seen = log.sequence;
            }
        });
        p.hline(row.x_range(), row.bottom(), (1., EDGE));
        let foot = Rect::from_min_max(r.left_bottom() - vec2(0., bottom), r.max);
        let body = Rect::from_min_max(
            row.left_bottom() + vec2(12., 8.),
            foot.right_top() - vec2(12., 6.),
        );
        self.resume |= changed || old_level != self.level;
        let query = self.filter.trim().to_ascii_lowercase();
        let matches = log
            .entries
            .iter()
            .filter(|entry| self.accepts(entry, &query))
            .collect::<Vec<_>>();
        if matches.is_empty() {
            self.follow = true;
            p.text(
                body.center(),
                Align2::CENTER_CENTER,
                if log.entries.is_empty() {
                    "Waiting for this window’s next event…"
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
                        let tint = entry.kind.tint();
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
                    if self.resume {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    }
                });
            self.resume = false;
            self.follow = area.state.clamped_offset().y + area.inner_rect.height() + 2.
                >= area.content_size.y;
        }
        p.hline(foot.x_range(), foot.top(), (1., EDGE));
        let copied = self
            .copied
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
        if self.follow {
            self.seen = log.sequence;
        }
        let unseen = log
            .sequence
            .saturating_sub(self.seen)
            .min(log.entries.len() as u64);
        let text = format!(
            "{} of {} lines    ·    Auto-scroll {}{}",
            matches.len(),
            log.entries.len(),
            if self.follow { "on" } else { "off" },
            if copied { "    ·    Copied" } else { "" }
        );
        p.circle_filled(
            foot.left_center() + vec2(12., 0.),
            3.,
            if log.connected { GREEN } else { MUTED },
        );
        let right = if self.follow { 70. } else { 166. };
        fit(
            &p,
            Rect::from_min_max(foot.min + vec2(22., 0.), foot.max - vec2(right, 0.)),
            &text,
            11.,
            MUTED,
        );
        if !self.follow {
            let jump = Rect::from_center_size(foot.right_center() - vec2(116., 0.), vec2(82., 21.));
            let title = if unseen == 0 {
                "Latest".to_owned()
            } else {
                format!("{unseen} new")
            };
            if ui
                .put(jump, Button::new(title))
                .on_hover_text("Jump to the latest line and resume auto-scroll")
                .clicked()
            {
                self.resume = true;
                ui.ctx().request_repaint();
            }
        }
        let clock = chrono::Local::now().format("%H:%M:%S");
        let suffix = if foot.width() > 650. && self.follow {
            format!("Last {CAPACITY} events · This session only    {clock}")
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
        log.online(false, false);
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
                    monitor.panel(ui, &mut log);
                    assert!(ui.min_rect().right() <= width + 1.);
                },
            );
            out.textures_delta.clear();
            assert!(out.platform_output.commands.is_empty());
            assert_eq!(log.entries.len(), CAPACITY);
        }
    }

    #[test]
    fn clear_keeps_monitor_live_and_copy_uses_only_the_new_events() {
        for width in [480., 920.] {
            let ctx = Context::default();
            desktop_style(&ctx);
            let mut monitor = Monitor::default();
            let mut log = Activity::default();
            log.online(false, false);
            let mut draw = |log: &mut Activity, click: Option<Pos2>| {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 280.))),
                    ..Default::default()
                };
                if let Some(pos) = click {
                    input.events.push(Event::PointerMoved(pos));
                    for pressed in [true, false] {
                        input.events.push(Event::PointerButton {
                            pos,
                            pressed,
                            button: PointerButton::Primary,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
                let mut output = ctx.run_ui(input, |ui| {
                    let area = ui.max_rect();
                    let body = Rect::from_min_max(area.min + vec2(0., 34.), area.max);
                    monitor.panel(&mut sub(ui, body, "monitor"), log);
                });
                output.textures_delta.clear();
                output
            };
            let point = |out: &FullOutput, label: &str| {
                out.shapes
                    .iter()
                    .find_map(|s| {
                        let Shape::Text(t) = &s.shape else {
                            return None;
                        };
                        let center = t.visual_bounding_rect().center();
                        (t.galley.text().contains(label) && s.clip_rect.contains(center))
                            .then_some(center)
                    })
                    .unwrap_or_else(|| panic!("Missing {label} at width {width}"))
            };
            let first = draw(&mut log, None);
            point(&first, "Connected to the host");
            let cleared = draw(&mut log, Some(point(&first, "Clear")));
            assert!(log.entries.is_empty() && cleared.platform_output.commands.is_empty());
            log.record(EventKind::ToolStarted);
            log.record(EventKind::ToolFinished);
            let updated = draw(&mut log, None);
            point(&updated, "Tool started");
            point(&updated, "Tool finished");
            let copied = draw(&mut log, Some(point(&updated, "Copy")));
            assert_eq!(
                copied.platform_output.commands,
                [OutputCommand::CopyText(log.summary())]
            );
            assert_eq!(log.summary().lines().count(), 2);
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
