use super::*;

const RELEASES: &str = "https://github.com/Nocturn3529/VARIANT-1/releases";

#[derive(Default)]
pub(in crate::ui) struct About {
    notice: Option<&'static str>,
    pending: Option<(String, Instant)>,
    latest: Option<Result<semver::Version, ()>>,
}

impl About {
    fn check(&mut self, now: Instant, allowed: bool) -> Option<Value> {
        if !allowed || self.pending.is_some() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        self.pending = Some((id.clone(), now + Duration::from_secs(15)));
        self.latest = None;
        Some(json!({"type":"desktop:release:check", "confirmed":true, "request_id":id}))
    }

    pub(super) fn receive(&mut self, value: &Value, now: Instant) -> bool {
        let Some((id, until)) = self.pending.as_ref() else {
            return false;
        };
        if value["request_id"] != *id {
            return false;
        }
        let found = value["version"]
            .as_str()
            .filter(|v| v.len() <= 128)
            .and_then(|v| semver::Version::parse(v).ok())
            .filter(|v| {
                v.pre.is_empty()
                    && now < *until
                    && value["type"] == "desktop:release:result"
                    && value["ok"] == true
                    && value.get("error").is_none()
            });
        self.latest = Some(found.ok_or(()));
        self.pending = None;
        true
    }

    pub(super) fn update_check(
        &mut self,
        ui: &mut Ui,
        version: Option<&str>,
        allowed: bool,
    ) -> Option<Value> {
        let now = Instant::now();
        if let Some((_, until)) = self.pending.as_ref() {
            if *until > now {
                ui.weak("Checking project releases…");
                ui.ctx().request_repaint_after(*until - now);
                return None;
            }
            self.latest = Some(Err(()));
            self.pending = None;
        }
        if let Some(result) = &self.latest {
            match result {
                Ok(latest) => {
                    let status = match version.and_then(|v| semver::Version::parse(v).ok()) {
                        Some(installed) if installed.cmp_precedence(latest).is_lt() => {
                            "Update available"
                        }
                        Some(_) => "No newer stable release",
                        None => "Latest stable release",
                    };
                    ui.label(format!("{status} · {latest}"));
                }
                Err(()) => {
                    ui.weak(
                        "Couldn’t verify the latest release. Try again or open the release page.",
                    );
                }
            }
        }
        ui.weak("Checks the latest stable release on GitHub. Installation is manual.");
        if ui
            .add_enabled(allowed, Button::new("Check for updates"))
            .on_disabled_hover_text("Available in the connected main window of a regular profile.")
            .clicked()
        {
            return self.check(now, allowed);
        }
        None
    }

    pub(in crate::ui) fn show(&mut self, ui: &mut Ui, logo: &TextureHandle, version: Option<&str>) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 96.), Sense::hover());
        ui.painter().rect_filled(rect, 0., INK);
        let width = (rect.width() * 0.42).clamp(96., 176.);
        let mark = rect.left_center() + vec2(20. + width / 2., 0.);
        wordmark(ui.painter(), logo, mark, width);
        let scene = Rect::from_min_max(
            pos2(
                (rect.left() + width + 36.).max(rect.right() - 375.),
                rect.top(),
            ),
            rect.max,
        );
        if scene.width() > 68. {
            crate::art::canvas_sample(ui, scene, logo, Canvas::Meadow);
        }
        self.panel(
            ui,
            version,
            #[cfg(target_os = "macos")]
            open_releases,
        );
    }

    fn panel(
        &mut self,
        ui: &mut Ui,
        version: Option<&str>,
        #[cfg(target_os = "macos")] open: impl FnOnce() -> bool,
    ) {
        let text = version.map_or_else(
            || "Version unavailable".to_owned(),
            |v| format!("Version {v}"),
        );
        ui.add(
            Label::new(RichText::new(text).monospace())
                .wrap()
                .selectable(true),
        );
        forms::section(ui, "Manual updates");
        self.releases(
            ui,
            #[cfg(target_os = "macos")]
            open,
        );
    }

    pub(in crate::ui) fn updates(
        &mut self,
        ui: &mut Ui,
        logo: &TextureHandle,
        version: Option<&str>,
    ) {
        Frame::new()
            .fill(PANEL)
            .inner_margin(10)
            .stroke((1., EDGE))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let (mark, _) = ui.allocate_exact_size(vec2(115., 32.), Sense::hover());
                    wordmark(ui.painter(), logo, mark.center(), 115.);
                    ui.add_space(6.);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.;
                        let build = if cfg!(feature = "bundled") {
                            "Native desktop"
                        } else {
                            "Development build"
                        };
                        ui.label(RichText::new(build).size(11.).color(MUTED));
                        let label = version.map_or_else(
                            || "Version unavailable".to_owned(),
                            |v| format!("Version {v}"),
                        );
                        ui.add(
                            Label::new(RichText::new(label).font(semibold(13.)))
                                .wrap()
                                .selectable(true),
                        );
                    });
                });
            });
        ui.add_space(4.);
        ui.label(RichText::new("Manual updates").font(semibold(13.)));
        self.releases(
            ui,
            #[cfg(target_os = "macos")]
            open_releases,
        );
    }

    fn releases(&mut self, ui: &mut Ui, #[cfg(target_os = "macos")] open: impl FnOnce() -> bool) {
        ui.add(
            Label::new(RichText::new(RELEASES).monospace())
                .wrap()
                .selectable(true),
        );
        ui.weak(
            "Check the app and platform before updating. Older releases may use a different profile.",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Copy release page address").clicked() {
                ui.ctx().copy_text(RELEASES.to_owned());
                self.notice = Some("Release page address copied.");
            }
            #[cfg(target_os = "macos")]
            if ui.button("Open releases in browser").clicked() {
                self.notice = Some(if open() {
                    "Asked your browser to open the project’s releases page."
                } else {
                    "Could not open the releases page. Copy the address and open it in your browser."
                });
            }
        });
        if let Some(message) = self.notice {
            ui.weak(message);
        }
    }
}

#[cfg(target_os = "macos")]
fn open_releases() -> bool {
    open_link(RELEASES)
}

#[cfg(target_os = "macos")]
pub(super) fn open_link(link: &'static str) -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let address = NSString::from_str(link);
    let Some(url) = NSURL::URLWithString(&address) else {
        return false;
    };
    url.absoluteString().as_deref() == Some(&*address)
        && NSWorkspace::sharedWorkspace().openURL(&url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_check_accepts_only_its_own_live_stable_release() {
        let mut panel = About::default();
        let now = Instant::now();
        assert!(panel.check(now, false).is_none());
        let cmd = panel.check(now, true).unwrap();
        assert!(panel.check(now, true).is_none());
        let mut reply = json!({"type":"desktop:release:result","ok":true,"request_id":"wrong","version":"1.2.3"});
        assert!(!panel.receive(&reply, now));
        reply["request_id"] = cmd["request_id"].clone();
        assert!(panel.receive(&reply, now));
        assert_eq!(panel.latest, Some(Ok(semver::Version::new(1, 2, 3))));
        assert!(!panel.receive(&reply, now));
        for version in ["v2.0.1", "2.0.0-alpha.1", "1.2.3\nmalicious"] {
            reply["request_id"] = panel.check(now, true).unwrap()["request_id"].clone();
            reply["version"] = version.into();
            assert!(panel.receive(&reply, now));
            assert_eq!(panel.latest, Some(Err(())));
        }
        reply["request_id"] = panel.check(now, true).unwrap()["request_id"].clone();
        reply["version"] = "3.0.1".into();
        assert!(panel.receive(&reply, now + Duration::from_secs(16)));
        assert_eq!(panel.latest, Some(Err(())));
    }

    fn frame(
        ctx: &Context,
        about: &mut About,
        version: Option<&str>,
        hit: Option<Pos2>,
        #[cfg(target_os = "macos")] open: impl FnMut() -> bool,
    ) -> FullOutput {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(226., 650.))),
            ..Default::default()
        };
        if let Some(pos) = hit {
            input.events.push(Event::PointerMoved(pos));
            for pressed in [true, false] {
                input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
        }
        #[cfg(target_os = "macos")]
        let mut open = open;
        let mut out = ctx.run_ui(input, |ui| {
            about.panel(
                ui,
                version,
                #[cfg(target_os = "macos")]
                &mut open,
            );
            assert!(ui.min_rect().right() <= 227.);
        });
        out.textures_delta.clear();
        out
    }

    fn hit(out: &FullOutput, name: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == name => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
    }

    #[test]
    fn version_and_manual_copy_never_open_a_url() {
        assert_eq!(
            RELEASES,
            "https://github.com/Nocturn3529/VARIANT-1/releases"
        );
        let ctx = Context::default();
        let mut about = About::default();
        let mut draw = |version: Option<&str>, target| {
            frame(
                &ctx,
                &mut about,
                version,
                target,
                #[cfg(target_os = "macos")]
                || panic!("unrequested navigation"),
            )
        };
        let waiting = draw(None, None);
        assert!(hit(&waiting, "Version unavailable").is_some());
        assert!(waiting.platform_output.commands.is_empty());
        for version in ["0.1.1-preview.4", "0.1.1-preview.5.cp277.1"] {
            let ready = draw(Some(version), None);
            assert!(hit(&ready, &format!("Version {version}")).is_some());
            assert!(hit(&ready, RELEASES).is_some());
            assert!(ready.platform_output.commands.is_empty());
            let copy = hit(&ready, "Copy release page address").unwrap();
            let clicked = draw(Some(version), Some(copy));
            assert_eq!(
                clicked.platform_output.commands,
                [OutputCommand::CopyText(RELEASES.into())]
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn opening_requires_one_click_and_never_retries_on_failure() {
        let ctx = Context::default();
        let mut about = About::default();
        let mut opens = 0;
        for success in [false, true] {
            let ready = frame(&ctx, &mut about, Some("0.1.1-preview.4"), None, || {
                panic!("automatic open")
            });
            let button = hit(&ready, "Open releases in browser").unwrap();
            let clicked = frame(
                &ctx,
                &mut about,
                Some("0.1.1-preview.4"),
                Some(button),
                || {
                    opens += 1;
                    success
                },
            );
            assert!(clicked.platform_output.commands.is_empty());
            assert!(about.notice.is_some_and(|s| s.starts_with(if success {
                "Asked"
            } else {
                "Could not"
            })));
            frame(&ctx, &mut about, None, None, || panic!("automatic retry"));
        }
        assert_eq!(opens, 2);
    }
}
