use super::Action;
use eframe::egui::{Context, ViewportId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedValue, Str, Value};

const UNAVAILABLE: &str = "Linux status notifier tray is unavailable in this session.";
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ICON_NAME: &str = "variant1-native";

const ID_ROOT: i32 = 0;
const ID_SHOW: i32 = 1;
const ID_SETTINGS: i32 = 2;
const ID_LIVE_LOGS: i32 = 3;
const ID_QUIT: i32 = 4;

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

type Pixmap = (i32, i32, Vec<u8>);
type ToolTip = (String, Vec<Pixmap>, String, String);
type MenuLayoutNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

struct Shared {
    pending: Mutex<Option<Action>>,
    context: Context,
}

impl Shared {
    fn queue(&self, action: Action) {
        if let Ok(mut slot) = self.pending.lock()
            && *slot != Some(Action::Quit)
        {
            *slot = Some(action);
        }
        self.context.request_repaint_of(ViewportId::ROOT);
    }

    fn take(&self) -> Option<Action> {
        self.pending.lock().ok()?.take()
    }
}

fn action_for_menu_id(id: i32) -> Option<Action> {
    match id {
        ID_SHOW => Some(Action::Show),
        ID_SETTINGS => Some(Action::Settings),
        ID_LIVE_LOGS => Some(Action::LiveLogs),
        ID_QUIT => Some(Action::Quit),
        _ => None,
    }
}

fn menu_label(id: i32) -> Option<&'static str> {
    match id {
        ID_SHOW => Some("Show VARIANT-1"),
        ID_SETTINGS => Some("Settings…"),
        ID_LIVE_LOGS => Some("Live Logs…"),
        ID_QUIT => Some("Quit VARIANT-1"),
        _ => None,
    }
}

fn png_to_argb32(bytes: &[u8]) -> Option<Pixmap> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    let mut argb = Vec::with_capacity(width as usize * height as usize * 4);
    for px in img.pixels() {
        let [r, g, b, a] = px.0;
        argb.extend_from_slice(&[a, r, g, b]);
    }
    Some((w, h, argb))
}

fn icon_pixmaps() -> Vec<Pixmap> {
    let mut out = Vec::with_capacity(2);
    if let Some(p) = png_to_argb32(include_bytes!("../../../../assets/tray/icon_32.png")) {
        out.push(p);
    }
    if let Some(p) = png_to_argb32(include_bytes!("../../../../assets/tray/icon_64.png")) {
        out.push(p);
    }
    out
}

fn owned_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(Str::from(s))).expect("string OwnedValue")
}

fn owned_bool(b: bool) -> OwnedValue {
    OwnedValue::try_from(Value::from(b)).expect("bool OwnedValue")
}

fn owned_i32(v: i32) -> OwnedValue {
    OwnedValue::try_from(Value::from(v)).expect("i32 OwnedValue")
}

fn item_properties(id: i32, filter: &[String]) -> HashMap<String, OwnedValue> {
    let include = |key: &str| filter.is_empty() || filter.iter().any(|name| name == key);
    let mut props = HashMap::new();
    if id == ID_ROOT {
        if include("children-display") {
            props.insert("children-display".to_owned(), owned_str("submenu"));
        }
        return props;
    }
    if let Some(label) = menu_label(id) {
        if include("type") {
            props.insert("type".to_owned(), owned_str("standard"));
        }
        if include("label") {
            props.insert("label".to_owned(), owned_str(label));
        }
        if include("enabled") {
            props.insert("enabled".to_owned(), owned_bool(true));
        }
        if include("visible") {
            props.insert("visible".to_owned(), owned_bool(true));
        }
        if include("disposition") {
            props.insert("disposition".to_owned(), owned_str("normal"));
        }
    }
    props
}

fn build_layout(parent_id: i32, depth: i32, filter: &[String]) -> MenuLayoutNode {
    if parent_id != ID_ROOT {
        let props = item_properties(parent_id, filter);
        return (parent_id, props, Vec::new());
    }
    let children = if depth == 0 {
        Vec::new()
    } else {
        [ID_SHOW, ID_SETTINGS, ID_LIVE_LOGS, ID_QUIT]
            .into_iter()
            .filter_map(|id| {
                let node: MenuLayoutNode = (id, item_properties(id, filter), Vec::new());
                OwnedValue::try_from(Value::from(node)).ok()
            })
            .collect()
    };
    (ID_ROOT, item_properties(ID_ROOT, filter), children)
}

struct StatusItem {
    shared: Arc<Shared>,
    pixmaps: Vec<Pixmap>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        ICON_NAME
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "VARIANT-1"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        // Quickshell prefers a non-empty IconName over the embedded IconPixmap and draws a
        // missing-icon placeholder when the raw AppImage's bundled hicolor icons are not in
        // the session icon theme. An empty name tells StatusNotifierItem hosts to use the
        // valid embedded pixmaps instead of guessing a theme icon.
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.pixmaps.clone()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        (
            ICON_NAME.to_owned(),
            Vec::new(),
            "VARIANT-1".to_owned(),
            String::new(),
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str(MENU_PATH).expect("valid static dbusmenu object path")
    }

    fn activate(&self, _x: i32, _y: i32) {
        self.shared.queue(Action::Show);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.shared.queue(Action::Show);
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

struct DBusMenu {
    shared: Arc<Shared>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl DBusMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, MenuLayoutNode) {
        (1, build_layout(parent_id, recursion_depth, &property_names))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let targets = if ids.is_empty() {
            vec![ID_ROOT, ID_SHOW, ID_SETTINGS, ID_LIVE_LOGS, ID_QUIT]
        } else {
            ids
        };
        targets
            .into_iter()
            .filter_map(|id| {
                let props = item_properties(id, &property_names);
                (!props.is_empty() || id == ID_ROOT).then_some((id, props))
            })
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> OwnedValue {
        item_properties(id, &[name.to_owned()])
            .remove(name)
            .unwrap_or_else(|| owned_i32(0))
    }

    fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
        if event_id == "clicked"
            && let Some(action) = action_for_menu_id(id)
        {
            self.shared.queue(action);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in events {
            if event_id == "clicked"
                && let Some(action) = action_for_menu_id(id)
            {
                self.shared.queue(action);
            }
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}

fn watcher_owner(conn: &Connection) -> Option<String> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(WATCHER_NAME,),
        )
        .ok()?;
    reply.body().deserialize::<String>().ok()
}

fn register(conn: &Connection, bus_name: &str) -> bool {
    conn.call_method(
        Some(WATCHER_NAME),
        WATCHER_PATH,
        Some(WATCHER_IFACE),
        "RegisterStatusNotifierItem",
        &(bus_name,),
    )
    .is_ok()
}

fn run_session(
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    ready: mpsc::SyncSender<Result<(), &'static str>>,
) {
    let pixmaps = icon_pixmaps();
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let bus_name = format!("org.kde.StatusNotifierItem-{}-{seq}", std::process::id());
    let conn = match zbus::blocking::connection::Builder::session().and_then(|builder| {
        builder
            .serve_at(
                ITEM_PATH,
                StatusItem {
                    shared: shared.clone(),
                    pixmaps,
                },
            )?
            .serve_at(
                MENU_PATH,
                DBusMenu {
                    shared: shared.clone(),
                },
            )?
            .name(bus_name.as_str())?
            .build()
    }) {
        Ok(conn) => conn,
        Err(_) => {
            let _ = ready.send(Err(UNAVAILABLE));
            return;
        }
    };

    let mut owner = watcher_owner(&conn);
    if owner.is_none() || !register(&conn, &bus_name) {
        let _ = ready.send(Err(UNAVAILABLE));
        return;
    }
    let _ = ready.send(Ok(()));

    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(250));
        if stop.load(Ordering::Acquire) {
            break;
        }
        let current = watcher_owner(&conn);
        if current != owner {
            if current.is_some() {
                let _ = register(&conn, &bus_name);
            }
            owner = current;
        }
    }
    drop(conn);
}

pub(super) struct Item {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Item {
    pub(super) fn install(ctx: &Context) -> Result<Self, &'static str> {
        let shared = Arc::new(Shared {
            pending: Mutex::new(None),
            context: ctx.clone(),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(1);
        let worker_shared = shared.clone();
        let worker_stop = stop.clone();
        let handle = thread::Builder::new()
            .name("variant1-linux-tray".into())
            .spawn(move || run_session(worker_shared, worker_stop, tx))
            .map_err(|_| UNAVAILABLE)?;
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                shared,
                stop,
                thread: Some(handle),
            }),
            _ => {
                stop.store(true, Ordering::Release);
                let _ = handle.join();
                Err(UNAVAILABLE)
            }
        }
    }

    pub(super) fn poll(&mut self) -> Option<Action> {
        self.shared.take()
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_expected_actions_and_unknown_ids_do_nothing() {
        assert_eq!(action_for_menu_id(ID_SHOW), Some(Action::Show));
        assert_eq!(action_for_menu_id(ID_SETTINGS), Some(Action::Settings));
        assert_eq!(action_for_menu_id(ID_LIVE_LOGS), Some(Action::LiveLogs));
        assert_eq!(action_for_menu_id(ID_QUIT), Some(Action::Quit));
        assert_eq!(action_for_menu_id(0), None);
        assert_eq!(action_for_menu_id(99), None);
    }

    #[test]
    fn bundled_tray_icons_convert_to_argb32_network_order() {
        let pixmaps = icon_pixmaps();
        assert_eq!(pixmaps.len(), 2);
        for (w, h, data) in pixmaps {
            assert!(w > 0 && h > 0);
            assert_eq!(data.len(), (w as usize) * (h as usize) * 4);
        }
    }

    #[test]
    fn empty_icon_name_lets_hosts_use_the_embedded_pixmaps() {
        let item = StatusItem {
            shared: Arc::new(Shared {
                pending: Mutex::new(None),
                context: Context::default(),
            }),
            pixmaps: icon_pixmaps(),
        };
        assert_eq!(item.icon_name(), "");
        assert_eq!(item.icon_pixmap().len(), 2);
    }

    #[test]
    fn queued_quit_is_never_overwritten_and_layout_lists_all_items() {
        let shared = Shared {
            pending: Mutex::new(None),
            context: Context::default(),
        };
        shared.queue(Action::Settings);
        assert_eq!(shared.take(), Some(Action::Settings));
        shared.queue(Action::Quit);
        shared.queue(Action::Show);
        assert_eq!(shared.take(), Some(Action::Quit));
        assert_eq!(shared.take(), None);

        let (root_id, root_props, children) = build_layout(ID_ROOT, -1, &[]);
        assert_eq!(root_id, ID_ROOT);
        assert!(root_props.contains_key("children-display"));
        assert_eq!(children.len(), 4);
        let (_, _, shallow) = build_layout(ID_ROOT, 0, &[]);
        assert!(shallow.is_empty());
    }
}
