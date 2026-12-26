use super::{Gate, Page, Tab, transfer::Request};
use crate::{art::PANEL, browser::store, widgets::sub};
use eframe::egui::*;
use std::time::{Duration, Instant};
use url::Url;
use wry::WebViewExtMacOS;

const WINDOW: Duration = Duration::from_secs(20);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Link {
    page: Page,
    destination: String,
    until: Instant,
}

impl Gate {
    pub(super) fn dismiss_link(&self) -> bool {
        self.link.take().is_some()
    }

    pub(super) fn offer_link(&self, req: Request<'_>, now: Instant) -> bool {
        if self.display().is_some()
            || self.link.borrow().is_some()
            || req.document == 0
            || req.url.contains('\\')
            || req.url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return false;
        }
        let Some(page) = self.eligible_page(&req) else {
            return false;
        };
        let Ok(dest) = Url::parse(req.url) else {
            return false;
        };
        if dest.as_str().len() > store::MAX_URL || dest.as_str() != req.url || !req.url.is_ascii() {
            return false;
        }
        self.link.replace(Some(Link {
            page,
            destination: dest.into(),
            until: now + WINDOW,
        }));
        true
    }

    pub(super) fn reviewed_link(&self, page: Option<&Page>, now: Instant) -> Option<Link> {
        let link = self.link.borrow().clone()?;
        if page != Some(&link.page) || now >= link.until || self.display().is_some() {
            self.dismiss_link();
            return None;
        }
        Some(link)
    }
}

impl Tab {
    fn link_page(&self, owner: &str, ready: bool) -> Option<Page> {
        let page = self.download_page(owner, ready)?;
        let window = self.view.as_ref()?.webview().window()?;
        (window.isVisible()
            && window.isKeyWindow()
            && window.attachedSheet().is_none()
            && !self.tracker.borrow().failed()
            && !self.downloads.converted())
        .then_some(page)
    }

    pub(in crate::browser) fn link_menu(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        owner: &str,
        ready: bool,
        room: bool,
    ) -> Option<(f32, Option<String>)> {
        let gate = &self.downloads.signals.gate;
        gate.link.borrow().as_ref()?;
        let page = self.link_page(owner, ready && ui.is_enabled() && area.height() >= 100.);
        let now = Instant::now();
        let link = gate.reviewed_link(page.as_ref(), now)?;
        self.popup.cancel();
        self.find = None;
        self.viewport.dismiss();
        let height = (area.height() - 36.).min(98.);
        let rect = Rect::from_min_size(area.min, vec2(area.width(), height));
        ui.painter().rect_filled(rect, 0., PANEL);
        let mut menu = sub(
            ui,
            rect.shrink(5.),
            ("local-link", owner, &self.meta.id, link.until),
        );
        ScrollArea::vertical()
            .min_scrolled_height(18.)
            .max_height(height - 40.)
            .auto_shrink([false, false])
            .show(&mut menu, |ui| {
                ui.add(
                    Label::new(RichText::new(&link.destination).monospace().size(11.))
                        .wrap()
                        .selectable(true),
                );
            });
        let mut open = false;
        let mut copy = false;
        let mut cancel = false;
        menu.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            open = ui
                .add_enabled(room, Button::new("Open in new tab").small())
                .on_disabled_hover_text("Close a tab first.")
                .clicked();
            copy = ui.small_button("Copy link").clicked();
            cancel = ui.small_button("Cancel").clicked();
        });
        ui.ctx()
            .request_repaint_after(link.until.saturating_duration_since(now));
        let mut destination = None;
        if open || copy || cancel {
            let current = self.link_page(owner, ready);
            let confirmed = gate
                .reviewed_link(current.as_ref(), Instant::now())
                .as_ref()
                == Some(&link);
            gate.dismiss_link();
            if confirmed && !cancel {
                if open && room {
                    destination = Some(link.destination);
                } else if copy {
                    ui.ctx().copy_text(link.destination);
                }
            }
            ui.ctx().request_repaint();
        }
        Some((height, destination))
    }
}
