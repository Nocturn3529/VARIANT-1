use super::{Browser, Tab, metrics::Metrics, report::Report};
use crate::{art::*, deck::Deck, widgets::sub};
use dispatch2::{DispatchQueue, DispatchTime, MainThreadBound};
use eframe::egui::*;
use objc2::{MainThreadMarker, rc::Retained, sel};
use objc2_foundation::NSObjectProtocol;
use objc2_web_kit::WKWebView;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};
use wry::{WebViewExtMacOS, WryWebView};

const ACCESS: Duration = Duration::from_secs(300);
const CONFIRM: Duration = Duration::from_secs(30);
const LIMIT: usize = 24;

fn supported(view: &WKWebView) -> bool {
    view.respondsToSelector(sel!(setInspectable:)) && view.respondsToSelector(sel!(isInspectable))
}

pub(super) fn disable(view: &WKWebView) {
    if supported(view) && unsafe { view.isInspectable() } {
        unsafe { view.setInspectable(false) };
    }
}

struct Inspection {
    view: Retained<WryWebView>,
    until: Instant,
}

impl Inspection {
    fn start(view: Retained<WryWebView>, now: Instant) -> Option<Rc<Self>> {
        let main = MainThreadMarker::new()?;
        let access = Rc::new(Self {
            view,
            until: now + ACCESS,
        });
        let weak = MainThreadBound::new(Rc::downgrade(&access), main);
        DispatchQueue::main()
            .after(DispatchTime::try_from(ACCESS).ok()?, move || {
                if let Some(main) = MainThreadMarker::new()
                    && let Some(active) = weak.get(main).upgrade()
                {
                    disable(&active.view);
                }
            })
            .ok()?;
        unsafe { access.view.setInspectable(true) };
        unsafe { access.view.isInspectable() }.then_some(access)
    }
}

impl Drop for Inspection {
    fn drop(&mut self) {
        disable(&self.view);
    }
}

#[derive(Default)]
pub(super) struct Diagnostics {
    pub(super) open: bool,
    rows: VecDeque<String>,
    state: Option<(u64, u64, &'static str)>,
    address: String,
    metrics: Metrics,
    request_inspector: bool,
    confirm: Option<Instant>,
    inspection: Option<Rc<Inspection>>,
    report: Option<Report>,
    draft: Option<[u8; 32]>,
    append: bool,
    notice: &'static str,
}

impl Diagnostics {
    pub(super) fn inspecting(&self) -> bool {
        self.confirm.is_some() || self.inspection.is_some()
    }

    fn record(&mut self, line: String) {
        if self.rows.len() >= LIMIT {
            self.rows.pop_front();
        }
        self.rows.push_back(line);
    }

    fn invalidate(&mut self) {
        self.metrics = Metrics::default();
        self.confirm = None;
        self.inspection = None;
        self.report = None;
        self.draft = None;
        self.append = false;
        self.notice = "";
    }

    pub(super) fn dismiss(&mut self) -> bool {
        if !self.open {
            return false;
        }
        if self.confirm.take().is_none() && self.report.take().is_none() {
            *self = Self::default();
        } else {
            self.draft = None;
            self.append = false;
        }
        true
    }

    fn track(&mut self, state: (u64, u64, &'static str), url: &str) {
        if self.state != Some(state) || self.address != url {
            self.invalidate();
            self.state = Some(state);
            self.address = url.into();
            self.record(state.2.into());
        }
    }

    fn settle(&mut self, now: Instant, document: u64) {
        if self.confirm.is_some_and(|until| now >= until) {
            self.confirm = None;
            self.notice = "Inspector request expired.";
        }
        if self
            .inspection
            .as_ref()
            .is_some_and(|a| now >= a.until || !unsafe { a.view.isInspectable() })
        {
            self.inspection = None;
            self.notice = "Inspection ended.";
        }
        if self.metrics.pending() {
            if let Some(text) = self.metrics.collect(document) {
                self.record(text);
            } else if !self.metrics.pending() {
                self.notice = "No page metrics available.";
            }
        }
    }

    fn preview(&mut self, owner: &str, tab: &str, document: u64, now: Instant) {
        let body = self
            .rows
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        self.report = Report::new(owner, tab, document, &body, now);
        self.draft = None;
        self.append = false;
        self.notice = if self.report.is_some() {
            ""
        } else {
            "No report available."
        };
    }

    fn apply(&mut self, deck: &mut Deck, tab: &str, document: u64, now: Instant) {
        let Some(report) = self.report.as_ref() else {
            return;
        };
        let current = deck
            .current()
            .map(|c| <[u8; 32]>::from(Sha256::digest(c.draft.as_bytes())));
        if !report.current(&deck.active, tab, document, now)
            || current.is_none()
            || self.draft.is_some() && current != self.draft
        {
            self.report = None;
            self.append = false;
            self.notice = "Review expired or the draft changed.";
        } else if std::mem::take(&mut self.append) {
            let added = self.report.take().is_some_and(|report| {
                self.draft.is_some() && report.append(deck, tab, document, now)
            });
            self.notice = if added {
                "Added to this chat’s draft."
            } else {
                "Could not add to this draft."
            };
        }
        self.draft = current;
    }
}

impl Browser {
    /// Exercise real WebKit metrics on the local tab-image fixture. No inspector or draft.
    #[cfg(feature = "smoke")]
    pub(crate) fn sample_for_smoke(&mut self, owner: &str, ctx: &Context) -> bool {
        assert!(self.open && !self.has_work(owner));
        assert!(self.local_owner.as_ref().is_some_and(|(id, _)| id == owner));
        let group = self.groups.get_mut(owner).unwrap();
        let tab = &mut group.tabs[group.current];
        assert!(tab.local_document() && tab.mount.is_none());
        let diagnostic = &mut tab.diagnostics;
        assert!(diagnostic.inspection.is_none() && diagnostic.report.is_none());
        assert!(diagnostic.notice.is_empty(), "{}", diagnostic.notice);
        if !diagnostic.open {
            diagnostic.open = true;
            ctx.request_repaint();
        } else if diagnostic
            .rows
            .iter()
            .any(|line| line.starts_with("Page metrics · viewport "))
        {
            assert!(diagnostic.rows.iter().all(|line| !line.contains("://")));
            assert!(diagnostic.dismiss());
            ctx.request_repaint();
            return true;
        } else if !diagnostic.metrics.pending() {
            diagnostic
                .metrics
                .sample(tab.view.as_ref().unwrap(), tab.document.get(), ctx);
        }
        false
    }

    pub(crate) fn apply_diagnostics(&mut self, deck: &mut Deck) {
        if !self.open
            || !deck.ready()
            || self.has_work(&deck.active)
            || self
                .local_owner
                .as_ref()
                .is_none_or(|(id, epoch)| id != &deck.active || *epoch != deck.epoch)
        {
            return;
        }
        let Some(group) = self.groups.get_mut(&deck.active) else {
            return;
        };
        let Some(tab) = group.tabs.get_mut(group.current) else {
            return;
        };
        if tab.diagnostics.open && tab.diagnostics.report.is_some() {
            if !tab.local_document() || !tab.valid_host() || tab.diagnostics.address != tab.loaded {
                tab.diagnostics.invalidate();
                return;
            }
            tab.diagnostics
                .apply(deck, &tab.meta.id, tab.document.get(), Instant::now());
        }
    }
}

impl Tab {
    pub(super) fn toggle_diagnostics(&mut self, inspector: bool) {
        let d = &mut self.diagnostics;
        if !inspector {
            if d.open {
                *d = Default::default()
            } else {
                d.open = true;
            }
        } else if d.inspecting() {
            d.confirm = None;
            d.inspection = None;
            d.notice = "Inspection off.";
        } else {
            d.open = true;
            d.request_inspector = true;
            d.report = None;
            d.draft = None;
            d.append = false;
        }
    }

    pub(super) fn stop_inspection(&mut self) {
        self.diagnostics.invalidate();
    }

    fn enable_inspection(&mut self, now: Instant) {
        let permitted = self
            .diagnostics
            .confirm
            .take()
            .is_some_and(|until| now < until);
        if !permitted
            || !self.diagnostics.open
            || !self.valid_host()
            || !self.local_document()
            || self.diagnostics.address != self.loaded
            || !self.downloads.observed()
        {
            return;
        }
        let Some(view) = self.view.as_ref().map(WebViewExtMacOS::webview) else {
            return;
        };
        if !supported(&view) || !view.window().is_some_and(|w| w.isKeyWindow()) {
            self.diagnostics.notice = "Inspector unavailable.";
            return;
        }
        self.diagnostics.inspection = Inspection::start(view, now);
        if self.diagnostics.inspection.is_some() {
            self.diagnostics.notice = "";
        } else {
            self.diagnostics.notice = "Inspector unavailable.";
        }
    }

    pub(super) fn diagnostics_panel(
        &mut self,
        ui: &mut Ui,
        guest: Rect,
        owner: &str,
        eligible: bool,
    ) -> f32 {
        if !self.diagnostics.open {
            return 0.;
        }
        if guest.height() < 92. || !self.local_tab() {
            self.diagnostics = Default::default();
            return 0.;
        }
        let live = eligible && self.local_document() && self.failure.is_none();
        let doc = self.document.get();
        let serial = self.tracker.borrow().serial();
        let status = if let Some(failure) = &self.failure {
            failure.message
        } else if self.loading.get() {
            "Loading page…"
        } else if live {
            "Page ready."
        } else {
            "Waiting for the current page."
        };
        let now = Instant::now();
        let origin = self.local_origin();
        let available = live
            && self.downloads.observed()
            && self.view.as_ref().is_some_and(|v| supported(&v.webview()));
        let diagnostic = &mut self.diagnostics;
        diagnostic.track((doc, serial, status), &self.loaded);
        if !live {
            diagnostic.invalidate();
        }
        diagnostic.settle(now, doc);
        if std::mem::take(&mut diagnostic.request_inspector) {
            if available {
                diagnostic.confirm = Some(now + CONFIRM);
            } else {
                diagnostic.notice = "Web Inspector requires a supported, loaded page.";
            }
        }
        let height = (guest.height() - 44.).min(225.);
        let rect = Rect::from_min_size(guest.min, vec2(guest.width(), height));
        ui.painter().rect_filled(rect, 0., PANEL);
        let mut panel = sub(
            ui,
            rect.shrink(5.),
            ("browser-diagnostics", owner, &self.meta.id, doc, serial),
        );
        let mut enable = false;
        let mut close = false;
        let reviewing = diagnostic.report.is_some();
        let confirming = diagnostic.confirm.is_some();
        ScrollArea::vertical().id_salt((reviewing, confirming))
            .min_scrolled_height(24.).max_height(height - 10.)
            .auto_shrink([false, false]).show(&mut panel, |ui| {
                ui.horizontal(|ui| {
                    close = ui.small_button("×").on_hover_text("Close diagnostics").clicked();
                    ui.strong("Console");
                    ui.add(Label::new(&origin).truncate()).on_hover_text(&origin);
                });
                if !live {
                    ui.weak("Open a page in this tab to sample performance or review Web Inspector access. Page JavaScript logs stay in Web Inspector.");
                }
                if let Some(report) = &diagnostic.report {
                    ui.weak("Review before adding to this chat. Nothing is sent.");
                    ui.add(Label::new(RichText::new(report.text()).monospace().size(11.)).wrap());
                    ui.horizontal(|ui| {
                        if ui.small_button("Cancel").clicked() {
                            diagnostic.report = None;
                        } else if ui.add_enabled(diagnostic.draft.is_some() && live, Button::new("Add to draft").small()).clicked() {
                            diagnostic.append = true;
                        }
                    });
                } else if confirming {
                    ui.label("Allow Web Inspector for this page for up to 5 minutes?");
                    ui.add(Label::new(RichText::new(&origin).monospace()).wrap());
                    ui.label("Connected inspectors may see private data, cookies and console output. They can run JavaScript and change the page. Use only with trusted devices.");
                    ui.horizontal(|ui| {
                        if ui.small_button("Cancel").clicked() {
                            diagnostic.confirm = None;
                        } else {
                            enable = ui.add_enabled(available, Button::new("Allow inspection").small()).clicked();
                        }
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(live && !diagnostic.metrics.pending(), Button::new("Sample").small())
                            .on_hover_text("Read page timing and aggregate resource counts once").clicked()
                            && let Some(view) = &self.view
                        {
                            diagnostic.notice = "";
                            diagnostic.metrics.sample(view, doc, ui.ctx());
                        }
                        if diagnostic.inspection.is_some() {
                            if ui.small_button("Stop inspection").clicked() {
                                diagnostic.inspection = None;
                            }
                        } else if ui.add_enabled(available, Button::new("Web Inspector…").small())
                            .on_disabled_hover_text("Web Inspector requires a supported, loaded user tab.").clicked()
                        {
                            diagnostic.confirm = Some(now + CONFIRM);
                        }
                        if ui.add_enabled(live && !diagnostic.rows.is_empty() && !diagnostic.metrics.pending()
                            && diagnostic.inspection.is_none(), Button::new("Draft…").small()).clicked()
                        {
                            diagnostic.preview(owner, &self.meta.id, doc, now);
                        }
                        if ui.small_button("Clear").clicked() {
                            diagnostic.rows.clear();
                            diagnostic.metrics = Default::default();
                            diagnostic.notice = "";
                        }
                    });
                    if let Some(inspect) = &diagnostic.inspection {
                        ui.label(format!("Inspection on · {}s left. In Safari’s Develop menu select this tab, then Console.", inspect.until.saturating_duration_since(now).as_secs()));
                    }
                    if diagnostic.metrics.pending() {
                        ui.weak("Sampling…");
                    }
                    if !diagnostic.notice.is_empty() {
                        ui.weak(diagnostic.notice);
                    }
                    for row in diagnostic.rows.iter().rev() {
                        ui.add(Label::new(RichText::new(row).monospace().size(11.)).wrap().selectable(true));
                    }
                }
            });
        if enable {
            self.enable_inspection(Instant::now());
        }
        if close {
            self.diagnostics = Default::default();
        }
        if self.diagnostics.inspection.is_some()
            || self.diagnostics.confirm.is_some()
            || self.diagnostics.report.is_some()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck() -> Deck {
        let mut deck = Deck::default();
        deck.online(7);
        deck.active = "a".into();
        deck.chats.entry("a".into()).or_default().loaded = true;
        deck
    }

    #[test]
    fn page_changes_clear_inspector_consent_and_cancel_the_review_snapshot() {
        let mut state = Diagnostics::default();
        let now = Instant::now();
        state.open = true;
        state.track((1, 1, "Ready"), "https://example.invalid/doc?name=private");
        state.confirm = Some(now + CONFIRM);
        state.settle(now + CONFIRM, 1);
        assert!(state.confirm.is_none() && state.inspection.is_none());
        state.confirm = Some(now + CONFIRM);
        state.track((1, 1, "Ready"), "https://example.invalid/new");
        assert!(state.confirm.is_none());
        state.preview("a", "tab", 1, now);
        let text = state.report.as_ref().unwrap().text();
        assert!(!text.contains("private") && !text.contains("example"));
        state.append = true;
        state.track((1, 2, "Loading"), "https://example.invalid/new");
        assert!(state.report.is_none() && !state.append && state.draft.is_none());
        for i in 1..100 {
            state.record(format!("Sample {i}"));
        }
        assert_eq!(state.rows.len(), LIMIT);
        assert_eq!(state.rows.back().unwrap(), "Sample 99");
        assert!(state.dismiss() && !state.open && state.rows.is_empty());
    }

    #[test]
    fn snapshot_needs_a_separate_confirmation_and_an_unchanged_draft() {
        let mut state = Diagnostics::default();
        let mut deck = deck();
        let now = Instant::now();
        state.track((5, 1, "Loaded"), "https://example.invalid/");
        state.preview("a", "tab", 5, now);
        state.apply(&mut deck, "tab", 5, now);
        assert!(deck.chats["a"].draft.is_empty());
        deck.chats.get_mut("a").unwrap().draft = "My note".into();
        state.append = true;
        state.apply(&mut deck, "tab", 5, now);
        assert!(state.report.is_none() && !state.append);
        assert_eq!(deck.chats["a"].draft, "My note");
        state.preview("a", "tab", 5, now);
        state.apply(&mut deck, "tab", 5, now);
        state.append = true;
        state.apply(&mut deck, "tab", 5, now);
        state.apply(&mut deck, "tab", 5, now);
        assert_eq!(
            deck.chats["a"].draft,
            "My note\n\nBrowser diagnostics\nLoaded"
        );
        assert!(deck.chats["a"].pending.is_none());
    }

    #[test]
    fn covered_disconnected_and_changed_owners_forget_the_local_review() {
        let mut deck = deck();
        let mut browser = Browser {
            open: true,
            local_owner: Some(("a".into(), deck.epoch)),
            ..Default::default()
        };
        let root = tempfile::tempdir().unwrap();
        let mut group = super::super::Group::new(root.path(), "a");
        group.add();
        browser.groups.insert("a".into(), group);
        let ctx = Context::default();
        for case in 0..3 {
            let tab = &mut browser.groups.get_mut("a").unwrap().tabs[0];
            tab.diagnostics.open = true;
            tab.diagnostics.confirm = Some(Instant::now() + CONFIRM);
            match case {
                0 => {
                    deck.active = "b".into();
                    browser.prepare(&ctx, &eframe::Frame::_new_kittest(), &deck);
                }
                1 => browser.hide(),
                _ => browser.disconnect(),
            }
            let state = &browser.groups["a"].tabs[0].diagnostics;
            assert!(!state.open && state.confirm.is_none());
        }
    }
}
