use super::*;

const RELEASES: &str = "https://github.com/Nocturn3529/VARIANT-1/releases";

#[derive(Default)]
pub(in crate::ui) struct About {
    notice: Option<&'static str>,
}

impl About {
    pub(in crate::ui) fn show(&mut self, ui: &mut Ui, version: Option<&str>) {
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
        ui.strong("About VARIANT-1");
        let text = version.map_or_else(
            || "Version unavailable".to_owned(),
            |v| format!("Version {v}"),
        );
        ui.add(Label::new(text).wrap().selectable(true));
        ui.add_space(4.);
        ui.label("Project releases");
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
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let address = NSString::from_str(RELEASES);
    let Some(url) = NSURL::URLWithString(&address) else {
        return false;
    };
    url.absoluteString().as_deref() == Some(&*address)
        && NSWorkspace::sharedWorkspace().openURL(&url)
}

#[cfg(test)]
mod tests {
    use super::*;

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
