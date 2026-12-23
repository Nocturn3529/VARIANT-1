use eframe::{Frame, egui};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use url::Url;

mod guest;
mod output;
#[cfg(test)]
mod tests;
mod transfer;
use guest::{Guest, Session};

const TAB_LIMIT: usize = 16;
const TOTAL_LIMIT: usize = 32;
const ADDRESS_LIMIT: usize = 8192;
const INVALID: &str = "Enter an HTTP or HTTPS address without a username or password.";
const UNAVAILABLE: &str =
    "Couldn’t open a private browser. Check the Microsoft Edge WebView2 Runtime and try again.";

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    pub tabs: Vec<Tab>,
    pub active: Option<u64>,
    pub error: Option<String>,
    pub downloads: Vec<Download>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Tab {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub can_reload: bool,
}

#[derive(Debug)]
pub(super) enum Command {
    Add,
    Select(u64),
    Close(u64),
    Navigate(u64, String),
    Back(u64),
    Forward(u64),
    Reload(u64),
    Stop(u64),
    Save(u64),
    Cancel(u64),
    Dismiss(u64),
}

#[derive(Clone, Debug)]
pub(super) struct Download {
    pub id: u64,
    pub tab: u64,
    pub source: String,
    pub name: String,
    pub received: u64,
    pub total: Option<u64>,
    pub phase: Phase,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Phase {
    Review,
    Choosing,
    Saving,
    Cancelling,
    Done,
    Failed,
    Cancelled,
}

fn address(raw: &str) -> Option<Url> {
    if raw.len() > ADDRESS_LIMIT || raw.contains(['\\', '\r', '\n', '\t', '\0']) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= ADDRESS_LIMIT)
        .then_some(url)
}

fn destination(input: &str) -> Option<String> {
    let raw = input.trim();
    if raw.is_empty() || raw.starts_with('/') || raw.contains(char::is_control) {
        return None;
    }
    let url = if raw.contains("://") {
        address(raw)?
    } else {
        address(&format!("https://{raw}"))?
    };
    Some(url.into())
}

struct Entry {
    tab: Tab,
    requested: Option<String>,
    guest: Option<Guest>,
}

#[derive(Default)]
struct Group {
    tabs: Vec<Entry>,
    active: Option<u64>,
    error: Option<String>,
    session: Option<Session>,
}

impl Group {
    fn entry(&mut self, id: u64) -> Option<&mut Entry> {
        self.tabs.iter_mut().find(|e| e.tab.id == id)
    }

    fn hide(&mut self) {
        for entry in &mut self.tabs {
            if let Some(guest) = &mut entry.guest {
                guest.hide();
            }
        }
    }

    fn add(&mut self, requested: Option<String>, count: usize) {
        if self.tabs.len() >= TAB_LIMIT || count >= TOTAL_LIMIT {
            self.error = Some("Close another browser tab to open a new one.".into());
            return;
        }
        self.hide();
        let id = next_id();
        self.tabs.push(Entry {
            tab: Tab {
                id,
                url: requested.clone().unwrap_or_default(),
                loading: requested.is_some(),
                ..Tab::default()
            },
            requested,
            guest: None,
        });
        self.active = Some(id);
        self.error = None;
    }

    fn close(&mut self, id: u64) {
        let Some(idx) = self.tabs.iter().position(|e| e.tab.id == id) else {
            return;
        };
        self.tabs.remove(idx);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(idx)
                .or_else(|| self.tabs.last())
                .map(|e| e.tab.id);
            self.error = None;
        }
    }

    fn retire(self) -> Option<guest::PrivateProfile> {
        drop(self.tabs);
        self.session.map(Session::retire)
    }
}

pub(super) struct Engine {
    data: PathBuf,
    groups: HashMap<String, Group>,
    retiring: Vec<guest::PrivateProfile>,
    #[cfg(feature = "smoke")]
    save_to: Option<PathBuf>,
}

impl Engine {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            data: data.to_owned(),
            groups: HashMap::new(),
            retiring: Vec::new(),
            #[cfg(feature = "smoke")]
            save_to: None,
        }
    }

    fn count(&self) -> usize {
        self.groups.values().map(|g| g.tabs.len()).sum()
    }

    pub(super) fn hide(&mut self) {
        for group in self.groups.values_mut() {
            group.hide();
        }
        self.tick();
    }

    pub(super) fn close_deleted(&mut self, owners: &[String]) {
        for key in owners {
            self.retire(key);
        }
    }

    fn retire(&mut self, owner: &str) {
        if let Some(profile) = self.groups.remove(owner).and_then(Group::retire)
            && !profile.exited(Duration::ZERO)
        {
            self.retiring.push(profile);
        }
    }

    fn tick(&mut self) {
        self.retiring
            .retain(|profile| !profile.exited(Duration::ZERO));
        let mut count = self.count();
        for group in self.groups.values_mut() {
            let mut open = None;
            for entry in &mut group.tabs {
                if let Some(g) = &mut entry.guest {
                    g.poll(&mut entry.tab);
                    if let Some(url) = g.new_tab() {
                        open = Some(url);
                    }
                    if let Some(error) = g.error() {
                        group.error = Some(error.into());
                    }
                }
            }
            if let Some(url) = open {
                group.add(Some(url), count);
                count += 1;
            }
        }
    }

    pub(super) fn snapshot(&mut self, owner: &str) -> State {
        self.tick();
        let Some(group) = self.groups.get(owner) else {
            return State::default();
        };
        State {
            tabs: group.tabs.iter().map(|e| e.tab.clone()).collect(),
            active: group.active,
            error: group.error.clone(),
            downloads: group
                .tabs
                .iter()
                .filter_map(|e| e.guest.as_ref()?.download())
                .collect(),
        }
    }

    pub(super) fn command(&mut self, owner: &str, cmd: Command) {
        if owner.is_empty() {
            return;
        }
        if matches!(cmd, Command::Add) {
            let count = self.count();
            self.groups
                .entry(owner.to_owned())
                .or_default()
                .add(None, count);
            return;
        }
        let Some(group) = self.groups.get_mut(owner) else {
            return;
        };
        match cmd {
            Command::Add => unreachable!(),
            Command::Close(id) => {
                group.close(id);
                if group.tabs.is_empty() {
                    self.retire(owner);
                }
            }
            Command::Select(id) => {
                if group.active != Some(id) && group.entry(id).is_some() {
                    group.hide();
                    group.active = Some(id);
                    group.error = None;
                }
            }
            Command::Navigate(id, raw) if group.active == Some(id) => {
                let Some(url) = destination(&raw) else {
                    group.error = Some(INVALID.into());
                    return;
                };
                group.error = None;
                if let Some(entry) = group.entry(id) {
                    entry.tab.loading = true;
                    entry.tab.url.clone_from(&url);
                    entry.requested = Some(url);
                }
            }
            Command::Back(id) | Command::Forward(id) | Command::Stop(id) | Command::Reload(id)
                if group.active == Some(id) =>
            {
                group.error = None;
                if let Some(entry) = group.entry(id) {
                    if matches!(cmd, Command::Stop(_)) {
                        entry.requested = None;
                        entry.tab.loading = false;
                    }
                    if let Some(g) = &mut entry.guest {
                        g.control(cmd);
                    } else if matches!(cmd, Command::Reload(_)) {
                        entry.requested = destination(&entry.tab.url);
                    }
                }
            }
            Command::Save(id) | Command::Cancel(id) | Command::Dismiss(id) => {
                for entry in &mut group.tabs {
                    if let Some(g) = &mut entry.guest
                        && g.download().is_some_and(|d| d.id == id)
                    {
                        if matches!(cmd, Command::Save(_)) && group.active != Some(entry.tab.id) {
                            return;
                        }
                        #[cfg(feature = "smoke")]
                        let chosen = if matches!(cmd, Command::Save(_)) && g.loopback() {
                            self.save_to.take()
                        } else {
                            None
                        };
                        #[cfg(not(feature = "smoke"))]
                        let chosen = None;
                        g.transfer(cmd, &self.data, chosen);
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn present(
        &mut self,
        frame: &Frame,
        ctx: &egui::Context,
        owner: &str,
        tab: u64,
        guest: egui::Rect,
    ) {
        self.tick();
        let mut bounds = guest * ctx.pixels_per_point();
        bounds = bounds.round();
        if !bounds.is_finite()
            || bounds.width() < 2.
            || bounds.height() < 2.
            || self.groups.get(owner).and_then(|g| g.active) != Some(tab)
        {
            self.hide();
            return;
        }
        for (key, group) in &mut self.groups {
            if key != owner {
                group.hide();
            }
        }
        let group = self.groups.get_mut(owner).unwrap();
        let Some(entry) = group.tabs.iter_mut().find(|e| e.tab.id == tab) else {
            return;
        };
        let requested = entry.requested.take();
        if entry.guest.is_none() && requested.is_some() {
            let created = Guest::create(frame, ctx, &mut group.session, entry.tab.id);
            match created {
                Ok(view) => entry.guest = Some(view),
                Err(_) => {
                    group.error = Some(UNAVAILABLE.into());
                    entry.tab.loading = false;
                    entry.tab.can_reload = true;
                    ctx.request_repaint();
                    return;
                }
            }
        }
        if let Some(view) = &mut entry.guest {
            if !view.show(bounds) {
                view.hide();
                group.error = Some("Couldn’t display this tab. Close it and try again.".into());
                return;
            }
            if let Some(url) = requested {
                view.navigate(&url);
            }
        }
    }

    #[cfg(feature = "smoke")]
    pub(super) fn visible(&self) -> Option<(&str, u64)> {
        self.groups.iter().find_map(|(id, group)| {
            let tab = group
                .tabs
                .iter()
                .find(|e| e.guest.as_ref().is_some_and(Guest::visible))?;
            Some((id.as_str(), tab.tab.id))
        })
    }

    #[cfg(feature = "smoke")]
    pub(super) fn smoke_save_to(&mut self, path: PathBuf) {
        self.save_to = Some(path);
    }

    #[cfg(feature = "smoke")]
    pub(super) fn smoke_click(&self, owner: &str, tab: u64, selector: &str) -> bool {
        self.groups
            .get(owner)
            .and_then(|g| g.tabs.iter().find(|e| e.tab.id == tab))
            .and_then(|e| e.guest.as_ref())
            .is_some_and(|g| g.click(selector))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.retiring
            .extend(self.groups.drain().filter_map(|(_, group)| group.retire()));
        let deadline = Instant::now() + Duration::from_secs(2);
        for profile in self.retiring.drain(..) {
            profile.exited(deadline.saturating_duration_since(Instant::now()));
        }
    }
}
