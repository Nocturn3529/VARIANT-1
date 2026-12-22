use super::{Tab, permitted};
use eframe::egui::Context;
use objc2::{MainThreadMarker, rc::Retained};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use wry::{WebView, WebViewExtMacOS};

mod native;

const WINDOW: Duration = Duration::from_secs(15);

fn allowed(url: &str) -> bool {
    url == "about:blank" || permitted(url)
}

struct Permit {
    deadline: Instant,
    page: String,
    document: u64,
}

#[derive(Default)]
struct Gate {
    permit: RefCell<Option<Permit>>,
}

impl Gate {
    fn arm(&self, page: &str, document: u64, now: Instant) {
        self.permit
            .replace((permitted(page) && document != 0).then(|| Permit {
                deadline: now + WINDOW,
                page: page.to_owned(),
                document,
            }));
    }

    fn pending(&self, page: &str, document: u64, now: Instant) -> bool {
        self.permit
            .borrow()
            .as_ref()
            .is_some_and(|p| p.page == page && document == p.document && now < p.deadline)
    }

    fn take(&self, page: &str, document: u64, now: Instant, target: &str, eligible: bool) -> bool {
        let pending = self.pending(page, document, now);
        self.permit.take();
        pending && eligible && allowed(target)
    }
}

#[derive(Default)]
pub(super) struct Local {
    gate: Rc<Gate>,
    delegate: Option<Retained<native::Delegate>>,
}

impl Local {
    pub(super) fn install(
        &mut self,
        view: &WebView,
        document: Rc<Cell<u64>>,
        ctx: &Context,
        main: MainThreadMarker,
    ) {
        self.delegate = native::Delegate::install(
            &view.webview(),
            self.gate.clone(),
            document,
            ctx.clone(),
            main,
        );
    }

    pub(super) fn cancel(&self) {
        self.gate.permit.take();
    }

    pub(super) fn close(&self) {
        self.cancel();
        if let Some(delegate) = &self.delegate {
            delegate.close();
        }
    }

    pub(super) fn active(&self) -> bool {
        self.delegate.as_ref().is_some_and(|d| d.active())
    }

    pub(super) fn origin(&self) -> Option<String> {
        self.delegate.as_ref()?.origin()
    }

    pub(super) fn layout(&self, view: &WebView) {
        if let Some(delegate) = &self.delegate {
            delegate.layout(&view.webview());
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.close();
    }
}

impl Tab {
    pub(super) fn popup_control(
        &mut self,
        ui: &mut eframe::egui::Ui,
        rect: eframe::egui::Rect,
        ready: bool,
    ) {
        let available = ready && self.popup.delegate.is_some() && !self.loading.get();
        let now = Instant::now();
        let armed = available
            && self
                .popup
                .gate
                .pending(&self.loaded, self.document.get(), now);
        let title = if armed {
            "Cancel pop-up permission"
        } else {
            "Allow one pop-up from this page for 15 seconds"
        };
        let hit = super::chrome::button(
            ui,
            rect,
            title,
            crate::widgets::Icon::Windows,
            available,
            armed,
        );
        if hit && !armed {
            self.find = None;
            self.downloads.invalidate();
            self.popup.gate.arm(&self.loaded, self.document.get(), now);
            ui.ctx().request_repaint_after(WINDOW);
        } else if !armed || hit {
            self.popup.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PAGE: &str = "https://example.test/login";
    const NEXT: &str = "https://accounts.example.test/start";

    #[test]
    fn one_explicit_open_for_a_single_document() {
        let gate = Gate::default();
        let now = Instant::now();
        assert!(!gate.take(PAGE, 17, now, NEXT, true));
        for target in [NEXT, "about:blank", "http://localhost:8080/return"] {
            gate.arm(PAGE, 17, now);
            assert!(gate.take(PAGE, 17, now, target, true));
            assert!(!gate.take(PAGE, 17, now, target, true));
        }
    }

    #[test]
    fn stale_and_untrusted_requests_consume_no_reusable_permission() {
        let gate = Gate::default();
        let now = Instant::now();
        for (page, document, time, target, eligible) in [
            (NEXT, 17, now, NEXT, true),
            (PAGE, 18, now, NEXT, true),
            (PAGE, 17, now + WINDOW, NEXT, true),
            (PAGE, 17, now, NEXT, false),
            (PAGE, 17, now, "file:///tmp/demo", true),
            (PAGE, 17, now, "https://someone@site.example/", true),
            (PAGE, 17, now, "javascript:void(0)", true),
            (PAGE, 17, now, "data:text/plain,x", true),
        ] {
            gate.arm(PAGE, 17, now);
            assert!(!gate.take(page, document, time, target, eligible));
            assert!(!gate.take(PAGE, 17, now, NEXT, true));
        }
    }

    #[test]
    fn leaving_the_tab_cancels_the_decision() {
        let mut tab = Tab::default();
        let now = Instant::now();
        tab.popup.gate.arm(PAGE, 17, now);
        tab.show(None);
        assert!(!tab.popup.gate.take(PAGE, 17, now, NEXT, true));
    }
}
