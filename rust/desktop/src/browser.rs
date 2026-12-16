use crate::{art::*, widgets::*};
mod bridge;
mod downloads;
pub(crate) mod manual;
pub(crate) mod preferences;
mod store;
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
    fn show(&mut self, bounds: Option<wry::Rect>) {
        if bounds.is_none() {
            self.downloads.invalidate();
        }
        let Some(view) = self.view.as_ref() else {
            return;
        };
        if let Some(bounds) = bounds
            && self.bounds != Some(bounds)
        {
            if view.set_bounds(bounds).is_err() {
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
    }

    fn build(
        &mut self,
        frame: &eframe::Frame,
        ctx: &Context,
        bounds: wry::Rect,
        storage: &Storage,
        url: &str,
    ) -> wry::Result<()> {
        let main = MainThreadMarker::new().expect("WebKit views run on the app thread");
        let config = unsafe {
            let config = WKWebViewConfiguration::new(main);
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
            .build_as_child(frame)?;
        self.downloads
            .install(&view, self.document.clone(), ctx, main);
        view.load_url(url)?;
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
    fn close(&mut self) {
        if self.bound == self.tabs[self.current].meta.id {
            self.bound.clear();
        }
        self.tabs.remove(self.current);
        if self.tabs.is_empty() {
            self.add();
        }
        self.current = self.current.min(self.tabs.len() - 1);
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

    pub fn hide(&mut self) {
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
        if owner.is_empty() || area.width() < 260. || area.height() < 95. || !self.open {
            self.hide();
            return;
        }
        let p = ui.painter().with_clip_rect(area);
        let header = Rect::from_min_size(area.min, vec2(area.width(), 31.));
        let add = Rect::from_center_size(header.right_center() - vec2(16., 0.), Vec2::splat(25.));
        let group = self
            .groups
            .entry(owner.into())
            .or_insert_with(|| Group::new(&self.profile, owner));
        if group.tabs.is_empty() {
            group.add();
        }
        if group.save_failed {
            let status =
                Rect::from_center_size(header.right_center() - vec2(35., 0.), Vec2::splat(11.));
            ui.interact(status, Id::unique("save-status"), Sense::hover())
                .on_hover_text("Could not save tabs for this chat.");
            p.circle_filled(status.center(), 3., Color32::LIGHT_RED);
        }
        if tool(ui, "New browser tab", add, Icon::Plus, false).clicked() {
            group.add();
        }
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
        let tabs = Rect::from_min_size(header.min + vec2(4., 0.), vec2(area.width() - 44., 31.));
        let mut bar = sub(ui, tabs, ("browser-tabs", owner));
        ScrollArea::horizontal()
            .id_salt(("tabs", owner))
            .show(&mut bar, |ui| {
                ui.horizontal(|ui| {
                    let mut close = false;
                    for (idx, tab) in group.tabs.iter().enumerate() {
                        let selected = idx == group.current;
                        let title = tab.title.borrow();
                        let text = if title.is_empty() { "Browser" } else { &title };
                        let hit = ui
                            .add_sized([116., 24.], Button::selectable(selected, text).truncate());
                        if selected && group.dirty {
                            hit.scroll_to_me(None);
                        }
                        if hit.on_hover_text(&tab.loaded).clicked() && !selected {
                            group.current = idx;
                            group.error.clear();
                            group.dirty = true;
                        }
                        if selected && ui.small_button("×").on_hover_text("Close tab").clicked() {
                            close = true
                        }
                    }
                    if close {
                        group.close()
                    }
                })
            });
        let tab = &mut group.tabs[group.current];
        let address = Rect::from_min_size(
            tabs.left_bottom() + vec2(4., 2.),
            vec2(area.width() - 16., 28.),
        );
        let mut controls = sub(ui, address, ("web-address", owner, group.current));
        let editor = Id::unique(("address", owner, group.current));
        let before = ui.memory(|m| m.has_focus(editor));
        if !before
            && let Some(url) = tab.committed_url()
            && permitted(&url)
            && url != tab.loaded
        {
            tab.address = url.clone();
            tab.loaded = url;
            group.dirty = true;
        }
        controls.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            if !covered && tab.downloads.controls(ui, tab.view.as_ref()) {
                return;
            }
            if ui.small_button("←").on_hover_text("Back").clicked()
                && let Some(view) = &tab.view
            {
                let _ = view.go_back();
            }
            if ui.small_button("→").on_hover_text("Forward").clicked()
                && let Some(view) = &tab.view
            {
                let _ = view.go_forward();
            }
            if ui.small_button("↻").on_hover_text("Reload").clicked()
                && let Some(view) = &tab.view
            {
                let _ = view.reload();
            }
            let field = ui.add(
                TextEdit::singleline(&mut tab.address)
                    .font(FontId::proportional(12.))
                    .id(editor)
                    .desired_width((ui.available_width() - 39.).max(40.))
                    .hint_text("Enter a web address"),
            );
            if group.focus {
                field.request_focus();
                group.focus = false;
            }
            let go = ui.small_button("Go");
            #[cfg(feature = "smoke")]
            {
                self.go_button = Some(go.rect.center());
            }
            navigate |=
                (field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) || go.clicked();
        });
        let guest = Rect::from_min_max(pos2(area.left() + 1., address.bottom() + 5.), area.max);
        let bounds = guest_bounds(guest, ui.ctx().zoom_factor());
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
        if tab.view.is_none() || !group.error.is_empty() {
            let empty = if group.error.is_empty() && !tab.loaded.is_empty() {
                "Press Go to reopen this page."
            } else if group.error.is_empty() {
                "Enter an address above to open a page."
            } else {
                group.error.as_str()
            };
            p.text(
                guest.center(),
                Align2::CENTER_CENTER,
                empty,
                FontId::proportional(12.),
                MUTED,
            );
        }
        for (chat, group) in &mut self.groups {
            for (index, tab) in group.tabs.iter_mut().enumerate() {
                let visible =
                    !covered && chat == owner && index == group.current && group.error.is_empty();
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
