use super::*;

struct Strip {
    compact: bool,
    short_version: bool,
    speech: bool,
    left: f32,
    right: f32,
    top: f32,
    height: f32,
}

impl Strip {
    fn new(r: Rect, speech: bool) -> Self {
        let width = r.width() - if speech { 104. } else { 0. };
        Self {
            compact: r.width() <= 1180.,
            short_version: width < 500.,
            speech,
            left: r.left() + 8.,
            right: r.right() - 7.,
            top: r.top() + 1.,
            height: r.height() - 2.,
        }
    }

    fn nav(&mut self, w: f32) -> Rect {
        let width = if self.compact { 32. } else { w };
        let rect = Rect::from_min_size(pos2(self.left, self.top), vec2(width, self.height));
        self.left += width + if self.compact { 0. } else { 4. };
        rect
    }

    fn end(&mut self, width: f32) -> Rect {
        self.right -= width;
        let area = Rect::from_min_size(pos2(self.right, self.top), vec2(width, self.height));
        self.right -= 4.;
        area
    }
}

fn nav(ui: &mut Ui, rect: Rect, icon: Icon, name: &str) -> Response {
    if rect.width() < 40. {
        tool(ui, name, rect, icon, false)
    } else {
        header::link(ui, rect, icon, name)
    }
}

fn footer_button(ui: &Ui, rect: Rect, name: &str, enabled: bool) -> Response {
    let hit = ui.interact(
        rect,
        ui.scope_id().with(name),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && (hit.hovered() || hit.has_focus()) {
        ui.painter().rect_filled(rect, 0., PANEL);
    }
    if enabled {
        hit.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        hit
    }
}

impl Desktop {
    pub(in crate::ui) fn footer(&mut self, ui: &mut Ui, area: Rect) {
        let p = ui.painter().clone();
        p.rect_filled(area, 0., INK);
        #[cfg(target_os = "macos")]
        let speaking = self.speech.can_stop();
        #[cfg(not(target_os = "macos"))]
        let speaking = false;
        let mut strip = Strip::new(area, speaking);
        if !self.pinned {
            if self.activity_visible() {
                let log = nav(ui, strip.nav(95.), Icon::Log, "Log monitor")
                    .on_hover_text("Open Log monitor in a separate window");
                self.manager.watch("Log monitor", &log);
                if log.clicked() {
                    self.footer_ui.logs(ui.ctx());
                    ui.ctx().request_repaint();
                }
            }
            let overview = nav(ui, strip.nav(78.), Icon::Gauge, "Overview")
                .on_hover_text("Overview · Inference, System, Cloud and Models");
            self.manager.watch("Overview", &overview);
            if overview.clicked() {
                self.footer_ui.overview();
                self.menu = false;
                ui.ctx().request_repaint();
            }
        }
        if strip.speech {
            #[cfg(target_os = "macos")]
            self.speech_stop(ui, area, strip.left - area.left());
            strip.left += 104.;
        }
        self.version_button(ui, &mut strip);
        if !self.windows.contains(&self.deck.active) && !self.deck.active.is_empty() {
            self.mutation_button(ui, &mut strip);
            let cached = self.cache_tokens();
            let rect = strip.end(if strip.short_version { 31. } else { 101. });
            let hit = footer_button(ui, rect, "prompt cache", true);
            let (state, color) = match cached {
                Some(0) => ("cold", Color32::from_rgb(145, 177, 221)),
                Some(_) => ("warm", Color32::from_rgb(137, 211, 170)),
                None => ("—", MUTED),
            };
            let x = rect.left_center();
            symbol(&p, x + vec2(13., 0.), Icon::Cache, color);
            if !strip.short_version {
                label(
                    &p,
                    x + vec2(26., 0.),
                    &format!("Cache {state}"),
                    11.,
                    SECONDARY,
                );
            }
            let summary = cached.map_or_else(
                || "Prompt cache usage was not reported for the latest request.".to_owned(),
                |n| {
                    format!(
                        "The last model request reused {} prompt tokens.",
                        token_count(n)
                    )
                },
            );
            hit.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    hit.enabled(),
                    format!("Session runtime. {summary}"),
                )
            });
            self.manager.watch("Session runtime", &hit);
            let hit = hit.on_hover_text(format!("{summary}\nOpen session runtime"));
            self.runtime_popup(ui, &hit, cached);
        } else {
            self.footer_ui.runtime.popup = None;
        }
        if !self.pinned {
            self.footer_status(ui, &strip);
        }
    }

    fn version_button(&mut self, ui: &mut Ui, strip: &mut Strip) {
        let title = self
            .application_version
            .as_ref()
            .map_or_else(|| "Updates".to_owned(), |v| format!("v{v}"));
        let p = ui.painter();
        let width = p
            .layout_no_wrap(title.clone(), FontId::proportional(11.), MUTED)
            .size()
            .x;
        let rect = strip.end(if strip.short_version {
            30.
        } else {
            (width + 30.).min(139.)
        });
        let hit = footer_button(ui, rect, "updates", true);
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), "Open updates"));
        self.manager.watch("Open updates", &hit);
        if hit
            .on_hover_text(format!("Manual updates · {title}"))
            .clicked()
        {
            self.footer_ui.open(Dialog::Updates);
            self.menu = false;
            ui.ctx().request_repaint();
        }
        if !strip.short_version {
            fit(
                p,
                Rect::from_min_max(rect.min + vec2(6., 0.), rect.max - vec2(19., 0.)),
                &title,
                11.,
                MUTED,
            );
        }
        symbol(
            p,
            rect.right_center() - vec2(if strip.short_version { 15. } else { 10. }, 0.),
            Icon::ChevronRight,
            MUTED,
        );
        p.vline(rect.left() - 3., rect.shrink(6.).y_range(), (1., EDGE));
        strip.right -= 4.;
    }

    fn mutation_button(&mut self, ui: &mut Ui, strip: &mut Strip) {
        let Some(chat) = self.deck.current().filter(|chat| chat.mutation.visible()) else {
            return;
        };
        let state = &chat.mutation;
        let enabled = !self.pinned && self.deck.can_toggle_mutation();
        let text = state.label();
        let p = ui.painter();
        let width = p
            .layout_no_wrap(text.into(), FontId::proportional(11.), SECONDARY)
            .size()
            .x;
        let rect = strip.end((width + 34.).min(153.));
        let hit = footer_button(ui, rect, "Mutation", enabled);
        let color = if !enabled {
            MUTED
        } else if state.enabled() {
            GREEN
        } else {
            SECONDARY
        };
        symbol(p, rect.left_center() + vec2(13., 0.), Icon::Helix, color);
        fit(
            p,
            Rect::from_min_max(rect.min + vec2(25., 0.), rect.max - vec2(3., 0.)),
            text,
            11.,
            color,
        );
        hit.widget_info(|| {
            WidgetInfo::selected(
                Role::Switch,
                enabled && hit.enabled(),
                state.enabled(),
                "Mutation",
            )
        });
        let hint = if self.pinned {
            "Dock this chat to change Mutation."
        } else {
            state.hint(chat.pending.is_some())
        };
        let hit = hit.on_hover_text(hint);
        if enabled {
            self.manager.watch("Mutation", &hit);
            if hit.clicked() {
                let request = self.deck.toggle_mutation();
                self.post(request);
            }
        }
    }

    fn footer_status(&self, ui: &mut Ui, strip: &Strip) {
        let pending = self
            .deck
            .current()
            .and_then(|c| c.pending.as_ref().map(|p| (p, c.controls.pause)));
        let (name, color) = match pending {
            _ if self.deck.epoch == 0 => ("Offline", Color32::LIGHT_RED),
            None if self.deck.setting.as_ref().is_some_and(|s| s.future) => {
                ("Saving default…", MUTED)
            }
            None if self.deck.setting.is_some() => ("Switching model…", MUTED),
            None => return,
            Some((t, _)) if t.stopping => ("Stopping", MUTED),
            Some(_) if self.browser_waiting() => ("Waiting", MUTED),
            Some((_, Pause::Paused)) => ("Paused", MUTED),
            Some((_, Pause::Pausing)) => ("Pausing", MUTED),
            Some(_) => ("Working", GREEN),
        };
        let rect = Rect::from_min_size(
            pos2(strip.left, strip.top),
            vec2((strip.right - strip.left).clamp(0., 130.), strip.height),
        );
        if rect.width() < 15. {
            return;
        }
        ui.painter()
            .circle_filled(rect.left_center() + vec2(7., 0.), 2.5, color);
        if rect.width() > 57. {
            fit(
                ui.painter(),
                Rect::from_min_max(rect.min + vec2(16., 0.), rect.max),
                name,
                11.,
                color,
            );
        }
        let host = "Rust host";
        ui.interact(
            rect,
            ui.scope_id().with("connection status"),
            Sense::hover(),
        )
        .on_hover_text(format!("{name} · {host}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menus_and_widgets_share_the_square_compact_desktop_style() {
        let ctx = Context::default();
        desktop_style(&ctx);
        let style = ctx.global_style();
        let visuals = &style.visuals;
        assert_eq!(visuals.window_corner_radius, CornerRadius::ZERO);
        assert_eq!(visuals.menu_corner_radius, CornerRadius::ZERO);
        for widget in [
            &visuals.widgets.noninteractive,
            &visuals.widgets.inactive,
            &visuals.widgets.hovered,
            &visuals.widgets.active,
            &visuals.widgets.open,
        ] {
            assert_eq!(widget.corner_radius, CornerRadius::ZERO);
        }
        assert_eq!(style.text_styles[&TextStyle::Body].size, 13.);
        assert_eq!(style.text_styles[&TextStyle::Button].size, 12.);
        assert_eq!(style.spacing.button_padding, vec2(7., 3.));
    }

    #[test]
    fn footer_keeps_both_actions_when_labels_collapse() {
        for width in [760., 830., 980., 1160., 1180., 1181., 1470.] {
            let r = Rect::from_min_size(Pos2::ZERO, vec2(width, 25.));
            let mut bar = Strip::new(r, false);
            let log = bar.nav(95.);
            let overview = bar.nav(78.);
            assert_eq!(log.width(), if width <= 1180. { 32. } else { 95. });
            assert_eq!(overview.width(), if width <= 1180. { 32. } else { 78. });
            assert!(log.right() <= overview.left());
            assert!(!bar.short_version);
        }
    }

    #[test]
    fn footer_buttons_fit_at_minimum_width_even_during_speech() {
        for w in 480..=1300 {
            for speech in [true, false] {
                let mut s =
                    Strip::new(Rect::from_min_size(Pos2::ZERO, vec2(w as f32, 25.)), speech);
                s.nav(95.);
                s.nav(78.);
                if speech {
                    s.left += 104.;
                }
                s.end(if s.short_version { 30. } else { 139. });
                s.right -= 4.;
                s.end(153.);
                s.end(if s.short_version { 31. } else { 101. });
                assert!(s.left <= s.right, "{w} {speech}");
            }
        }
    }
}
