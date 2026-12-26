// Wry's load_url discards WKNavigation. Keep the returned object alive until
// settlement so a cancelled load cannot finish (or fail) its replacement.
use super::Tab;
use objc2::rc::Retained;
use objc2_foundation::{NSString, NSURL, NSURLRequest};
use objc2_web_kit::WKNavigation;
use std::{
    cell::{Cell, RefCell},
    ops::Deref,
    ptr,
    rc::Rc,
};
use wry::{WebView, WebViewExtMacOS};

pub(super) type Tracker = Rc<RefCell<Load<Retained<WKNavigation>>>>;

pub(super) struct Load<T> {
    current: Option<T>,
    issued: bool,
    serial: u64,
    failed: bool,
    changed: bool,
    submitted: Option<String>,
    pub(super) manual: bool,
    reason: &'static str,
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Self {
            current: None,
            issued: false,
            serial: 0,
            failed: false,
            changed: false,
            submitted: None,
            manual: false,
            reason: "Page failed to load.",
        }
    }
}

impl<T: Deref> Load<T> {
    fn matches(&self, navigation: Option<&T::Target>) -> bool {
        self.current
            .as_deref()
            .zip(navigation)
            .is_some_and(|(a, b)| ptr::eq(a, b))
    }

    pub(super) fn issue(&mut self, token: T) {
        self.serial = self.serial.wrapping_add(1);
        self.current = Some(token);
        self.issued = true;
        self.failed = false;
        self.changed = false;
        self.submitted = None;
        self.manual = false;
        self.reason = "Page failed to load.";
    }

    // A page can initiate its own navigation. A prior callback arriving
    // between loadRequest and didStart for the new request cannot replace it.
    pub(super) fn started(&mut self, token: T) {
        if !self.matches(Some(&*token)) {
            if self.issued {
                return;
            }
            self.issue(token);
        }
        self.issued = false;
    }

    pub(super) fn serial(&self) -> u64 {
        self.serial
    }

    pub(super) fn failed(&self) -> bool {
        self.failed
    }

    pub(super) fn unsuccessful(&self, serial: u64) -> bool {
        self.failed || self.serial != serial
    }

    pub(super) fn same_document(&mut self) {
        self.current = None;
        self.issued = false;
    }

    pub(super) fn settle(&mut self, token: Option<&T::Target>, failed: bool) -> bool {
        if !self.matches(token) {
            return false;
        }
        self.same_document();
        self.failed = failed;
        self.changed = true;
        true
    }
}

pub(super) struct Observer {
    pub(super) tracker: Tracker,
    pub(super) document: Rc<Cell<u64>>,
    loading: Rc<Cell<bool>>,
    previous: Rc<Cell<u64>>,
}

impl Observer {
    pub(super) fn new(tab: &Tab) -> Self {
        Self {
            tracker: tab.tracker.clone(),
            document: tab.document.clone(),
            loading: tab.loading.clone(),
            previous: tab.previous_document.clone(),
        }
    }

    pub(super) fn matches(&self, token: Option<&WKNavigation>) -> bool {
        self.tracker.borrow().matches(token)
    }

    pub(super) fn fail(&self, token: Option<&WKNavigation>, reason: &'static str) -> bool {
        if !self.tracker.borrow_mut().settle(token, true) {
            return false;
        }
        // A provisional page-driven load still has the prior document, even
        // when WebKit turns a user click into a download.
        if self.loading.get() {
            self.invalidate();
        }
        self.tracker.borrow_mut().reason = reason;
        true
    }

    pub(super) fn invalidate(&self) {
        let mut load = self.tracker.borrow_mut();
        load.same_document();
        load.failed = true;
        load.changed = true;
        load.reason = "The page stopped responding.";
        self.loading.set(false);
        // A failed load is not proof a dispatched click reached its target.
        self.previous.set(0);
        self.document.set(super::next_document());
    }
}

impl Tab {
    pub(super) fn stop_loading(&mut self) {
        if self.view.is_some() && self.loading.get() {
            self.stop_inspection();
            self.outline = None;
            self.popup.cancel();
            let observer = Observer::new(self);
            observer.invalidate();
            self.tracker.borrow_mut().reason = "Loading stopped.";
            if let Some(view) = &self.view {
                unsafe { view.webview().stopLoading() };
            }
        }
    }
    pub(super) fn load(&self, view: &WebView, url: &str) -> Result<(), ()> {
        let ns_url = NSURL::URLWithString(&NSString::from_str(url)).ok_or(())?;
        let request = NSURLRequest::requestWithURL(&ns_url);
        let navigation = unsafe { view.webview().loadRequest(&request) }.ok_or(())?;
        let mut load = self.tracker.borrow_mut();
        load.issue(navigation);
        load.submitted = Some(if url == "about:blank" {
            String::new()
        } else {
            url.into()
        });
        Ok(())
    }

    pub(super) fn reconcile_navigation(&mut self) -> bool {
        let mut load = self.tracker.borrow_mut();
        if !load.changed {
            return false;
        }
        if load.failed {
            let submitted = load.submitted.take();
            if submitted.as_deref() == Some(self.address.as_str()) {
                self.address.clone_from(&self.loaded);
            }
            load.changed = false;
            let retry = submitted.filter(|url| load.manual && super::permitted(url));
            let reason = load.reason;
            drop(load);
            if !self.meta.internal && !self.downloads.converted() {
                self.address_failure(reason, retry);
            }
            return false;
        }
        drop(load);
        let Some(url) = self.committed_url() else {
            return false;
        };
        let mut load = self.tracker.borrow_mut();
        load.changed = false;
        let submitted = load.submitted.take();
        drop(load);
        self.failure = None;
        let editing =
            self.address != self.loaded && submitted.as_deref() != Some(self.address.as_str());
        if !editing && url == "about:blank" {
            self.address.clear();
        }
        self.record_commit(url, editing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_same_url_replacement_rejects_foreign_missing_and_late_callbacks() {
        let old = Rc::new(10);
        let new = Rc::new(10);
        let mut load = Load::default();
        load.issue(old.clone());
        let prior = load.serial();
        load.issue(new.clone());
        let current = load.serial();
        load.started(old.clone());
        assert!(load.unsuccessful(prior));
        assert!(!load.settle(Some(&old), true));
        load.started(new.clone());
        assert!(!load.settle(None, true));
        assert!(!load.settle(Some(&old), false));
        assert!(load.matches(Some(&new)));
        assert!(!load.unsuccessful(current));
        assert!(load.settle(Some(&new), true));
        assert!(load.unsuccessful(current));
        assert!(!load.settle(Some(&new), false));
        assert!(load.failed());
        load.started(old.clone());
        assert!(load.settle(Some(&old), false));
        assert!(!load.failed());
        assert!(load.unsuccessful(current));
    }

    #[test]
    fn failure_drops_only_the_submitted_address_and_keeps_the_tab() {
        let mut tab = Tab::default();
        let observer = Observer::new(&tab);
        let id = tab.meta.id.clone();
        tab.record_commit("https://previous.invalid/".into(), false);
        for (manual, editing) in [(false, false), (true, false), (true, true)] {
            tab.loading.set(true);
            tab.previous_document.set(71);
            tab.address = "https://pending.invalid/".into();
            tab.tracker.borrow_mut().submitted = Some(tab.address.clone());
            tab.tracker.borrow_mut().manual = manual;
            if editing {
                tab.address = "new draft".into();
            }
            assert!(!observer.fail(None, "Page failed to load."));
            assert!(tab.loading.get());
            observer.invalidate();
            assert!(!tab.loading.get());
            assert_eq!(tab.previous_document.get(), 0);
            assert!(!tab.reconcile_navigation());
            assert_eq!(tab.meta.id, id);
            assert_eq!(tab.loaded, "https://previous.invalid/");
            assert_eq!(tab.address, if editing { "new draft" } else { &tab.loaded });
            let failure = tab.failure.as_ref().unwrap();
            assert_eq!(
                failure.retry.as_deref(),
                manual.then_some("https://pending.invalid/")
            );
            assert_eq!(failure.message, "The page stopped responding.");
            assert!(!tab.reconcile_navigation());
            assert!(tab.failure.is_some());
        }
    }
}
