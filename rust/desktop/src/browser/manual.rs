pub(crate) use super::bridge::snapshot::PendingImage;
use super::{Browser, Tab, bridge::snapshot, permitted};
use crate::deck::mentions::Reference;
use eframe::egui::Context;
use url::Url;
use wry::WebViewExtMacOS;

pub(crate) fn mention_url(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= super::store::MAX_URL
        && value.chars().count() <= 2000
        && super::store::restorable(value) == value
        && Url::parse(value).is_ok_and(|url| {
            url.fragment().is_none()
                && !url.query_pairs().any(|(key, _)| {
                    let name = key.to_ascii_lowercase();
                    name.contains("credential") || name.contains("assertion")
                })
        })
}

fn tab_reference(owner: &str, tab: &Tab) -> Option<Reference> {
    if tab.popup.active()
        || !tab.valid_host()
        || tab.diagnostics.open
        || tab.meta.internal
        || tab.loading.get()
        || tab.document.get() == 0
        || tab.loaded != tab.address
    {
        return None;
    }
    let view = tab.view.as_ref()?;
    let native = view.webview();
    if unsafe { native.isLoading() } || view.url().ok()? != tab.loaded {
        return None;
    }
    let title = unsafe { native.title() }
        .map(|s| s.to_string())
        .unwrap_or_default();
    if title.as_str() != tab.title.borrow().as_str() {
        return None;
    }
    Reference::tab(owner, &tab.meta.id, &title, &tab.loaded, tab.document.get())
}

#[derive(PartialEq, Eq)]
pub(crate) struct Page {
    owner: String,
    tab: String,
    epoch: u64,
    address: String,
    pub origin: String,
    viewport: (u32, u32),
}

impl Page {
    fn pin(owner: &str, tab: &Tab) -> Option<Self> {
        if tab.popup.active() || !tab.valid_host() || tab.diagnostics.open || tab.outline.is_some()
        {
            return None;
        }
        let view = tab.view.as_ref()?;
        let address = view.url().ok()?;
        let native = view.webview();
        if unsafe { native.isLoading() } {
            return None;
        }
        let bounds = native.bounds().size;
        let viewport = (bounds.width.round() as u32, bounds.height.round() as u32);
        Self::bind(owner, tab, address, viewport)
    }

    fn bind(owner: &str, tab: &Tab, address: String, viewport: (u32, u32)) -> Option<Self> {
        let epoch = tab.document.get();
        if owner.is_empty()
            || tab.meta.id.is_empty()
            || tab.meta.internal
            || tab.loading.get()
            || epoch == 0
            || address != tab.loaded
            || address != tab.address
            || !permitted(&address)
        {
            return None;
        }
        if viewport.0 == 0 || viewport.1 == 0 {
            return None;
        }
        Some(Self {
            owner: owner.into(),
            tab: tab.meta.id.clone(),
            epoch,
            origin: Url::parse(&address).ok()?.origin().ascii_serialization(),
            address,
            viewport,
        })
    }

    pub fn current(&self, browser: &Browser, chat: &str) -> bool {
        self.owner == chat
            && browser
                .manual_tab(chat)
                .and_then(|tab| Self::pin(chat, tab))
                .as_ref()
                == Some(self)
    }

    pub fn capture(&self, browser: &Browser, ctx: &Context) -> Option<PendingImage> {
        let tab = browser.manual_tab(&self.owner)?;
        if !tab.visible || !tab.meta.presented || Self::pin(&self.owner, tab).as_ref() != Some(self)
        {
            return None;
        }
        Some(snapshot::request(tab.view.as_ref()?, ctx))
    }
}

impl Browser {
    pub(crate) fn can_mention_tabs(&self, owner: &str) -> bool {
        self.registered()
            && self.bridge.mentions
            && !self.has_work(owner)
            && !self.preferences.busy()
            && self
                .preferences
                .current
                .as_ref()
                .is_none_or(|s| s.selection.embedded && !s.requires_choice)
            && self
                .groups
                .get(owner)
                .is_some_and(|g| !g.tabs.is_empty() && g.error.is_empty())
    }

    pub(crate) fn mention_tabs(&self, owner: &str) -> Vec<Reference> {
        if !self.can_mention_tabs(owner) {
            return vec![];
        }
        self.groups[owner]
            .tabs
            .iter()
            .filter_map(|tab| tab_reference(owner, tab))
            .collect()
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn fixture_select(&mut self, owner: &str, index: usize) {
        let group = self.groups.get_mut(owner).unwrap();
        assert!(index < group.tabs.len());
        group.current = index;
    }

    fn manual_tab(&self, owner: &str) -> Option<&Tab> {
        let group = self.groups.get(owner)?;
        if !self.open || !group.error.is_empty() {
            return None;
        }
        group.tabs.get(group.current)
    }

    pub fn visible_page(&self, owner: &str) -> Option<Page> {
        let tab = self.manual_tab(owner)?;
        if !tab.visible || !tab.meta.presented {
            return None;
        }
        Page::pin(owner, tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(address: &str) -> Tab {
        let tab = Tab {
            address: address.into(),
            loaded: address.into(),
            ..Default::default()
        };
        tab.document.set(1);
        tab
    }

    #[test]
    fn mentions_require_a_current_embedded_registration_and_a_live_document() {
        let tmp = tempfile::tempdir().unwrap();
        let mut browser = Browser::new(tmp.path());
        for malformed in ["request_id", "schema", "embedded", "available", "none"] {
            let request = browser.register(true);
            let mut receipt = serde_json::json!({"type":"browser:host:registered","available":true,"request_id":request["request_id"]});
            if malformed != "none" {
                receipt[malformed] = serde_json::json!(false);
            }
            browser.receive(&receipt);
            assert_eq!(browser.bridge.mentions, malformed == "none");
        }
        assert!(browser.mention_tabs("a").is_empty());
        assert!(tab_reference("a", &fixture("https://example.invalid/")).is_none());
        browser.disconnect();
        assert!(!browser.bridge.mentions);
    }

    #[test]
    fn tab_image_pins_exact_chat_tab_document_address_and_viewport() {
        let address = "https://example.invalid:8443/path?key=sample#fragment";
        let mut tab = fixture(address);
        let bind = |tab: &Tab| Page::bind("a", tab, address.to_owned(), (800, 600));
        let page = bind(&tab).unwrap();
        assert_eq!(page.origin, "https://example.invalid:8443");
        assert!(bind(&tab).as_ref() == Some(&page));
        assert!(bind(&fixture(address)).as_ref() != Some(&page));
        assert!(Page::bind("b", &tab, address.into(), (800, 600)).as_ref() != Some(&page));
        assert!(Page::bind("a", &tab, address.into(), (801, 600)).as_ref() != Some(&page));
        tab.document.set(2);
        assert!(bind(&tab).as_ref() != Some(&page));
        tab.document.set(1);
        tab.loading.set(true);
        assert!(bind(&tab).is_none());
        tab.loading.set(false);
        tab.address = "https://example.invalid:8443/other".into();
        assert!(bind(&tab).is_none());
        tab.loaded.clone_from(&tab.address);
        assert!(Page::bind("a", &tab, tab.address.clone(), (800, 600)).as_ref() != Some(&page));
        tab.meta.internal = true;
        assert!(Page::bind("a", &tab, tab.address.clone(), (800, 600)).is_none());
    }

    #[test]
    fn tab_image_rejects_blank_or_private_destinations() {
        for address in [
            "about:blank",
            "file:///private",
            "https://guest:secret@example.invalid",
            "data:text/plain,note",
        ] {
            assert!(Page::bind("a", &fixture(address), address.into(), (16, 16)).is_none());
        }
    }
}
