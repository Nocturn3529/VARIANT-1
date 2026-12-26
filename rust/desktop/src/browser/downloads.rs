use super::Tab;
use eframe::egui::{Context, Rect, Ui};
use objc2::{MainThreadMarker, rc::Retained};
use std::{
    cell::Cell,
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};
use transfer::{Display, Gate, Page};
use wry::{WebView, WebViewExtMacOS};
mod history;
mod links;
mod native;
mod output;
mod transfer;

#[derive(Default)]
struct Signals {
    gate: Gate,
    converted: Cell<bool>,
}
impl Signals {
    fn invalidate(&self) {
        self.gate.bind(None);
        self.gate.dismiss_link();
    }
}

#[derive(Default)]
pub(super) struct Local {
    signals: Rc<Signals>,
    delegate: Option<Retained<native::Delegate>>,
}
impl Drop for Local {
    fn drop(&mut self) {
        self.invalidate();
        self.signals.gate.history.take();
    }
}

impl Local {
    pub(super) fn observed(&self) -> bool {
        self.delegate.is_some()
    }

    pub(super) fn dismiss_link(&self) -> bool {
        self.signals.gate.dismiss_link()
    }

    pub(super) fn reviewing_link(&self) -> bool {
        self.signals.gate.link.borrow().is_some()
    }

    pub fn install(
        &mut self,
        view: &WebView,
        navigation: super::navigation::Observer,
        ctx: &Context,
        main: MainThreadMarker,
    ) {
        self.delegate = native::Delegate::install(
            &view.webview(),
            self.signals.clone(),
            navigation,
            ctx.clone(),
            main,
        );
    }

    pub fn invalidate(&self) {
        self.signals.invalidate();
    }

    pub fn converted(&self) -> bool {
        self.signals.converted.get()
    }

    pub fn start_navigation(&self) {
        self.invalidate();
        self.signals.converted.set(false);
    }

    pub(super) fn controls_active(&self) -> bool {
        self.signals.gate.display().is_some()
    }

    pub(super) fn history(&self, ui: &mut Ui, area: Rect, owner: &str, id: &str) -> f32 {
        self.signals
            .gate
            .history
            .borrow_mut()
            .show(ui, area, owner, id)
    }

    pub fn controls(&self, ui: &mut Ui, view: Option<&WebView>) -> bool {
        let gate = &self.signals.gate;
        let Some(display) = gate.display() else {
            return false;
        };
        if !matches!(display, Display::Notice(_)) && ui.small_button("Cancel").clicked() {
            gate.cancel();
            return true;
        }
        match display {
            Display::Awaiting => {
                ui.label("Waiting for the file…");
            }
            Display::Review(label) => {
                if ui
                    .small_button("Save…")
                    .on_hover_text("Choose a new local file")
                    .clicked()
                {
                    gate.review(|name, source| {
                        native::choose(name, source, &view?.webview(), ui.ctx())
                    });
                }
                ui.add(eframe::egui::Label::new(&label).truncate())
                    .on_hover_text(label);
            }
            Display::Choosing => {
                ui.label("Choosing a local file…");
            }
            Display::Saving => {
                ui.label("Saving locally…");
            }
            Display::Notice(message) => {
                if ui.small_button("Done").clicked() {
                    gate.cancel()
                }
                ui.add(eframe::egui::Label::new(message).truncate())
                    .on_hover_text(message);
            }
        }
        true
    }
}

impl Tab {
    pub(super) fn committed_url(&self) -> Option<String> {
        let view = self.view.as_ref()?;
        if self.tracker.borrow().failed()
            || self.downloads.converted()
            || self.loading.get()
            || unsafe { view.webview().isLoading() }
        {
            return None;
        }
        view.url().ok()
    }

    fn download_page(&self, owner: &str, eligible: bool) -> Option<Page> {
        if !eligible
            || !self.valid_host()
            || self.diagnostics.open
            || self.outline.is_some()
            || self.popup.active()
            || self.downloads.delegate.is_none()
            || !self.meta.presented
            || !self.visible
            || self.meta.internal
            || self.loading.get()
            || self.document.get() == 0
            || self.address != self.loaded
            || !super::permitted(&self.loaded)
        {
            return None;
        }
        let view = self.view.as_ref()?.webview();
        if unsafe { view.isLoading() } && !self.downloads.converted() {
            return None;
        }
        let page = unsafe { view.URL()? }.absoluteString()?.to_string();
        if page != self.loaded || view.isHiddenOrHasHiddenAncestor() {
            return None;
        }
        Some(Page {
            owner: owner.into(),
            tab: self.meta.id.clone(),
            document: self.document.get(),
            view: ptr::from_ref::<objc2_web_kit::WKWebView>(&view) as usize,
            address: page,
        })
    }

    pub(super) fn update_download(
        &mut self,
        owner: &str,
        eligible: bool,
        ctx: &Context,
        profile: &std::path::Path,
    ) {
        if self.downloads.converted() && self.loading.replace(false) {
            self.address.clone_from(&self.loaded);
        }
        let gate = &self.downloads.signals.gate;
        gate.bind(self.download_page(owner, eligible));
        if gate.busy() {
            gate.tick(Instant::now(), profile);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests;
