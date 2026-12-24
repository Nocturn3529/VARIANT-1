use crate::{art::*, widgets::*};
mod bridge;
mod chrome;
#[cfg(test)]
mod chrome_tests;
mod downloads;
mod find;
pub(crate) mod manual;
mod navigation;
mod popup;
pub(crate) mod preferences;
mod store;
mod tabs;
mod viewport;
use self::store::Saved;
use eframe::egui::*;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_web_kit::{WKWebViewConfiguration, WKWebsiteDataStore};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};
use url::Url;
use wry::{
    NewWindowResponse, WebView, WebViewBuilder, WebViewBuilderExtMacos,
    dpi::{LogicalPosition, LogicalSize},
};

fn guest_bounds(guest: Rect, zoom: f32) -> wry::Rect {
    let left = (guest.left() * zoom).ceil();
    let top = (guest.top() * zoom).ceil();
    wry::Rect {
        position: LogicalPosition::new(left, top).into(),
        size: LogicalSize::new(
            (guest.right() * zoom).floor() - left,
            (guest.bottom() * zoom).floor() - top,
        )
        .into(),
    }
}

type Storage = OnceCell<Retained<WKWebsiteDataStore>>;

fn next_document() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn permitted(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

// The embedded browser has no user review flow for device permissions.
// Keep Wry closed even if the optional pop-up delegate cannot be installed.
fn permission(_: wry::PermissionKind) -> wry::PermissionResponse {
    wry::PermissionResponse::Deny
}

fn target(address: &str) -> Option<String> {
    let input = address.trim();
    if input.is_empty() {
        return None;
    }
    let value = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    permitted(&value).then_some(value)
}

#[derive(Default)]
struct Tab {
    meta: bridge::Meta,
    downloads: downloads::Local,
    popup: popup::Local,
    find: Option<find::Find>,
    viewport: viewport::Viewport,
    tracker: navigation::Tracker,
    loading: Rc<Cell<bool>>,
    document: Rc<Cell<u64>>,
    previous_document: Rc<Cell<u64>>,
    address: String,
    title: Rc<RefCell<String>>,
    loaded: String,
    view: Option<WebView>,
    visible: bool,
    bounds: Option<wry::Rect>,
}

impl Tab {
    fn record_commit(&mut self, url: String, editing: bool) -> bool {
        if url == "about:blank" {
            let dirty = !self.loaded.is_empty();
            if self.address == self.loaded || (dirty && !editing) {
                self.address.clear();
            }
            self.loaded.clear();
            self.title.borrow_mut().clear();
            return dirty;
        }
        if url == self.loaded || !permitted(&url) {
            return false;
        }
        if !editing {
            self.address.clone_from(&url);
        }
        self.loaded = url;
        true
    }

    fn show(&mut self, bounds: Option<wry::Rect>) {
        if bounds.is_none() {
            self.popup.close();
            self.find = None;
            self.viewport.dismiss();
            self.downloads.invalidate();
        }
        let Some(view) = self.view.as_ref() else {
            return;
        };
        if let Some(bounds) = bounds
            && self.bounds != Some(bounds)
        {
            if view.set_bounds(bounds).is_err() {
                self.popup.close();
                let _ = view.set_visible(false);
                self.visible = false;
                return;
            }
            self.bounds = Some(bounds);
        }
        let visible = bounds.is_some();
        if self.visible != visible && view.set_visible(visible).is_ok() {
            self.visible = visible;
            if !visible {
                let _ = view.focus_parent();
            }
        }
        if visible {
            self.popup.layout(view);
        }
    }

    fn build(
        &mut self,
        frame: &eframe::Frame,
        ctx: &Context,
        bounds: wry::Rect,
        storage: &Storage,
        url: &str,
    ) -> Result<(), ()> {
        let main = MainThreadMarker::new().expect("WebKit views run on the app thread");
        let config = unsafe {
            let config = WKWebViewConfiguration::new(main);
            config
                .preferences()
                .setJavaScriptCanOpenWindowsAutomatically(false);
            config.setWebsiteDataStore(
                storage.get_or_init(|| WKWebsiteDataStore::nonPersistentDataStore(main)),
            );
            config
        };
        let title = self.title.clone();
        let update = ctx.clone();
        let refresh = ctx.clone();
        let loading = self.loading.clone();
        let document = self.document.clone();
        let previous_document = self.previous_document.clone();
        let view = WebViewBuilder::new()
            .with_webview_configuration(config)
            .with_focused(false)
            .with_visible(false)
            .with_bounds(bounds)
            .with_devtools(false)
            .with_autoplay(false)
            .with_background_color((10, 11, 11, 255))
            .with_navigation_handler(|value| value == "about:blank" || permitted(&value))
            .with_permission_handler(permission)
            .with_download_started_handler(|_, _| false)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_document_title_changed_handler(move |text| {
                *title.borrow_mut() = text.chars().filter(|c| !c.is_control()).take(160).collect();
                update.request_repaint();
            })
            .with_on_page_load_handler(move |event, _| {
                match event {
                    wry::PageLoadEvent::Started => {
                        previous_document.set(document.replace(next_document()));
                        loading.set(true);
                    }
                    wry::PageLoadEvent::Finished => loading.set(false),
                }
                refresh.request_repaint()
            })
            .build_as_child(frame)
            .map_err(|_| ())?;
        self.downloads
            .install(&view, navigation::Observer::new(self), ctx, main);
        self.popup.install(&view, self.document.clone(), ctx, main);
        self.load(&view, url)?;
        self.view = Some(view);
        Ok(())
    }
}

struct Group {
    tabs: Vec<Tab>,
    current: usize,
    storage: Storage,
    error: String,
    focus: bool,
    reveal: bool,
    dirty: bool,
    save_failed: bool,
    bound: String,
}

impl Group {
    fn new(profile: &Path, owner: &str) -> Self {
        let (current, tabs) = if let Some(saved) = Saved::load(profile, owner) {
            let tabs = saved
                .addresses
                .into_iter()
                .map(|address| {
                    let title = Url::parse(&address)
                        .ok()
                        .and_then(|url| url.host_str().map(String::from))
                        .unwrap_or_default();
                    Tab {
                        loaded: address.clone(),
                        address,
                        title: Rc::new(RefCell::new(title)),
                        ..Default::default()
                    }
                })
                .collect();
            (saved.current, tabs)
        } else {
            (0, Vec::new())
        };
        Self {
            tabs,
            current,
            storage: Storage::new(),
            error: String::new(),
            focus: true,
            reveal: true,
            dirty: false,
            save_failed: false,
            bound: String::new(),
        }
    }
    fn add(&mut self) {
        if self.tabs.len() >= store::LIMIT {
            self.error = "Close a tab before opening another page.".into();
            return;
        }
        self.tabs.push(Tab::default());
        self.current = self.tabs.len() - 1;
        self.focus = true;
        self.dirty = true;
        self.error.clear();
    }
}

#[derive(Default)]
pub struct Browser {
    bridge: bridge::Bridge,
    pub preferences: preferences::Preferences,
    groups: HashMap<String, Group>,
    profile: PathBuf,
    pub open: bool,
    pub(crate) capture_available: bool,
    capture_request: Option<(String, manual::Page)>,
    #[cfg(feature = "smoke")]
    pending: Option<(String, String)>,
    #[cfg(feature = "smoke")]
    pub go_button: Option<Pos2>,
}

impl Browser {
    pub fn new(data: &Path) -> Self {
        Self {
            profile: data.join("browser-tabs"),
            ..Default::default()
        }
    }

    pub(crate) fn take_capture_request(&mut self) -> bool {
        self.capture_request.take().is_some_and(|(owner, page)| {
            !self.has_work(&owner) && self.visible_page(&owner).as_ref() == Some(&page)
        })
    }

    pub(crate) fn dismiss_controls(&mut self, owner: &str, ctx: &Context) -> bool {
        let Some(group) = self.groups.get_mut(owner) else {
            return false;
        };
        let Some(tab) = group.tabs.get_mut(group.current) else {
            return false;
        };
        if tab.viewport.dismiss() {
            ctx.request_repaint();
        } else if tab.find.is_some() {
            tab.toggle_find(ctx);
        } else {
            return false;
        }
        true
    }

    pub fn hide(&mut self) {
        self.capture_available = false;
        self.capture_request = None;
        for group in self.groups.values_mut() {
            for tab in &mut group.tabs {
                tab.meta.presented = false;
                if tab.visible {
                    tab.show(None);
                }
            }
        }
    }

    pub(crate) fn close_deleted(&mut self, affected: &[String]) {
        self.open = false;
        self.groups.retain(|owner, _| !affected.contains(owner));
    }

    #[cfg(feature = "smoke")]
    pub fn has_group(&self, owner: &str) -> bool {
        self.groups.contains_key(owner)
    }

    #[cfg(feature = "smoke")]
    pub fn probe(&mut self, owner: String, url: String) {
        self.open = true;
        self.pending = Some((owner, url));
    }

    #[cfg(feature = "smoke")]
    pub fn restored(&self, owner: &str, port: u16, names: &[&str]) -> bool {
        self.groups.get(owner).is_some_and(|group| {
            group.tabs.len() == names.len()
                && group.current == names.len() - 1
                && group.tabs.iter().zip(names).all(|(tab, name)| {
                    tab.view.is_none()
                        && tab.loaded == format!("http://127.0.0.1:{port}/{name}")
                        && tab.address == tab.loaded
                })
        })
    }

    #[cfg(feature = "smoke")]
    pub fn loaded(&self, owner: &str, title: &str, count: usize) -> bool {
        self.groups.get(owner).is_some_and(|group| {
            group.tabs.len() == count
                && group.tabs[group.current].visible
                && *group.tabs[group.current].title.borrow() == title
                && self
                    .groups
                    .values()
                    .flat_map(|g| &g.tabs)
                    .filter(|t| t.visible)
                    .count()
                    == 1
        })
    }

    #[cfg(feature = "smoke")]
    pub fn assert_guest_bounds(&self, owner: &str, pane: Rect, scale: f32) {
        let group = &self.groups[owner];
        let tab = &group.tabs[group.current];
        assert!(tab.visible);
        let actual = tab.view.as_ref().unwrap().bounds().unwrap();
        let expected = tab.bounds.unwrap();
        let position = actual.position.to_physical::<i32>(scale.into());
        let size = actual.size.to_physical::<u32>(scale.into());
        assert_eq!(position, expected.position.to_physical::<i32>(scale.into()));
        assert_eq!(size, expected.size.to_physical::<u32>(scale.into()));
        assert!(position.x as f32 >= pane.left() * scale);
        assert!(position.y as f32 > (pane.top() + 60.) * scale);
        assert_eq!(
            position.x + size.width as i32,
            (pane.right() * scale).floor() as i32
        );
        assert_eq!(
            position.y + size.height as i32,
            (pane.bottom() * scale).floor() as i32
        );
    }

    pub fn panel(
        &mut self,
        ui: &mut Ui,
        frame: &eframe::Frame,
        area: Rect,
        owner: &str,
        covered: bool,
    ) {
        let area = area.intersect(ui.clip_rect());
        self.capture_request = None;
        #[cfg(feature = "smoke")]
        {
            self.go_button = None;
        }
        if area.is_positive() {
            ui.painter().rect_filled(area, 0., INK);
        }
        if covered
            || !ui.is_enabled()
            || owner.is_empty()
            || area.width() < 260.
            || area.height() < 95.
            || !self.open
        {
            self.hide();
            return;
        }
        let mut panel = sub(ui, area, ("browser-pane", owner));
        let ui = &mut panel;
        let idle = !self.has_work(owner);
        let capture = std::mem::take(&mut self.capture_available);
        let page = if idle { self.visible_page(owner) } else { None };
        let p = ui.painter().with_clip_rect(area);
        let header = Rect::from_min_size(area.min, vec2(area.width(), chrome::TABS));
        let group = self
            .groups
            .entry(owner.into())
            .or_insert_with(|| Group::new(&self.profile, owner));
        if group.tabs.is_empty() {
            group.add();
        }
        let previous = group.tabs[group.current].meta.id.clone();
        group.strip(ui, header, owner);
        let mut navigate = false;
        #[cfg(feature = "smoke")]
        if let Some((id, url)) = self.pending.take() {
            assert_eq!(owner, id);
            if group.tabs[group.current].view.is_some() {
                group.add()
            }
            group.tabs[group.current].address = url;
            group.focus = false;
            navigate = true;
        }
        let tab = &mut group.tabs[group.current];
        if let Some(url) = tab.committed_url() {
            let editor = tab.address_id(ui);
            group.dirty |= tab.record_commit(url, ui.memory(|m| m.has_focus(editor)));
        }
        let ready = page.is_some()
            && tab.meta.id == previous
            && !navigate
            && !tab.downloads.controls_active()
            && !tab.downloads.converted();
        let address = Rect::from_min_size(header.left_bottom(), vec2(area.width(), chrome::NAV));
        let request = tab.bar(ui, address, &mut group.focus, capture, ready);
        #[cfg(feature = "smoke")]
        {
            self.go_button = request.go;
        }
        navigate |= request.navigate;
        if request.capture
            && let Some(page) = page
        {
            self.capture_request = Some((owner.into(), page));
        }
        if navigate {
            group.error.clear();
            if let Some(url) = target(&tab.address) {
                let outcome = tab.navigate(&url, &group.storage, ui.ctx(), frame);
                if outcome.is_err() {
                    group.error = "Could not open this page.".into()
                } else {
                    tab.meta.internal = false;
                    group.dirty = true;
                }
            } else {
                group.error = "Enter an HTTP or HTTPS address.".into()
            }
        }
        let mut guest = Rect::from_min_max(address.left_bottom() + vec2(1., 0.), area.max);
        let search = tab.search(ui, guest, ready && !navigate && guest.height() >= 64.);
        guest.min.y += search;
        let bounds = tab.viewport.show(
            ui,
            guest,
            &tab.meta.id,
            idle && !tab.popup.active() && !tab.loading.get() && !tab.downloads.controls_active(),
            tab.view.as_ref(),
        );
        if tab.view.is_none() || !group.error.is_empty() {
            let empty = if !group.error.is_empty() {
                group.error.as_str()
            } else if !tab.loaded.is_empty() {
                "Press Go to reopen this page."
            } else {
                "Enter an address to open a page."
            };
            if guest.height() > 90. {
                symbol(&p, guest.center() - vec2(0., 8.), Icon::Globe, MUTED);
            }
            p.text(
                guest.center() + vec2(0., 16.),
                Align2::CENTER_CENTER,
                empty,
                FontId::proportional(12.),
                MUTED,
            );
        }
        if tab.loading.get() {
            let time = ui.input(|i| i.time) as f32;
            let offset = (time * 3.).sin() * area.width() * 0.32;
            let center = address.center_bottom() + vec2(offset, -1.);
            p.rect_filled(
                Rect::from_center_size(center, vec2(area.width() * 0.35, 2.)),
                0.,
                PAPER,
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(40));
        }
        for (chat, group) in &mut self.groups {
            for (index, tab) in group.tabs.iter_mut().enumerate() {
                let visible = chat == owner && index == group.current && group.error.is_empty();
                tab.meta.presented = visible;
                tab.show(visible.then_some(bounds));
                if visible
                    && (tab.visible || tab.view.is_none())
                    && tab.meta.agent
                    && !tab.meta.shown
                    && !tab.meta.internal
                {
                    tab.meta.shown = true;
                    group.dirty = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delete_closes_only_affected_live_groups_and_preserves_saved_addresses() {
        let profile = tempfile::tempdir().unwrap();
        let mut browser = Browser::new(profile.path());
        let url = "http://127.0.0.1:1/synthetic";
        for id in ["a", "b", "c"] {
            let tab = Tab {
                loaded: url.into(),
                ..Default::default()
            };
            Saved::write(&browser.profile, id, 0, &[tab]).unwrap();
            browser
                .groups
                .insert(id.into(), Group::new(&browser.profile, id));
        }
        let a = browser.groups.get_mut("a").unwrap();
        a.tabs.clear();
        a.dirty = true;
        browser.open = true;
        browser.close_deleted(&["a".into(), "b".into()]);
        assert!(browser.finish(&Context::default()).is_empty());
        assert!(!browser.open);
        assert_eq!(browser.groups.len(), 1);
        assert!(browser.groups.contains_key("c"));
        for id in ["a", "b", "c"] {
            assert_eq!(Saved::load(&browser.profile, id).unwrap().addresses, [url]);
        }
    }

    #[test]
    fn native_view_stays_inside_fractional_panel_edges() {
        let pane = Rect::from_min_max(pos2(422.375, 104.13), pos2(879.50, 400.5));
        for zoom in [0.8, 1., 1.125, 1.5] {
            let bounds = guest_bounds(pane, zoom);
            let pos = bounds.position.to_logical::<i32>(2.);
            let size = bounds.size.to_logical::<i32>(2.);
            assert_eq!(pos.x, (pane.left() * zoom).ceil() as i32);
            assert_eq!(pos.y, (pane.top() * zoom).ceil() as i32);
            assert_eq!(pos.x + size.width, (pane.right() * zoom).floor() as i32);
            assert_eq!(pos.y + size.height, (pane.bottom() * zoom).floor() as i32);
        }
    }

    #[test]
    fn navigation_policy() {
        for url in [
            "file:///etc/profile",
            "javascript:alert(1)",
            "data:text/html,X",
            "https://a:b@localhost/",
            "variant1://app/",
        ] {
            assert!(!permitted(url));
        }
        assert_eq!(target("localhost:8100").unwrap(), "https://localhost:8100");
        assert!(permitted("http://127.0.0.1:8080/"));
    }
}
