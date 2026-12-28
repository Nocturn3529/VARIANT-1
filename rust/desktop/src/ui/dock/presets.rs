use super::*;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

const BUILTINS: [&str; 4] = ["Default", "Focus", "Terminal Deck", "Quad"];
const STORAGE: &str = "workbench-layouts-v1.json";
const MAX: usize = 16;
const LIMIT: u64 = 128 * 1024;

#[derive(Default)]
pub(super) struct Presets {
    loaded: bool,
    names: Vec<Layout>,
    draft: String,
    notice: &'static str,
}

// Only panel roles and proportions. Never retain a chat, URL, path, draft or command.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    name: String,
    columns: Vec<Vec<Pane>>,
    minimized: Vec<Pane>,
    hidden: bool,
    tabbed: bool,
    rail: Option<f32>,
    splits: Vec<(Pane, Pane, bool, f32)>,
}

fn builtin(name: &str) -> Option<Layout> {
    use Pane::{Changes, Chat, Files, Terminal};
    let columns = match name {
        "Default" => vec![vec![Chat], vec![Changes], vec![Files, Terminal]],
        "Focus" => vec![vec![Chat], vec![Files], vec![Changes], vec![Terminal]],
        "Terminal Deck" => vec![vec![Chat, Terminal], vec![Files, Changes]],
        "Quad" => vec![vec![Chat, Terminal], vec![Files, Changes]],
        _ => return None,
    };
    Some(Layout {
        name: name.into(),
        columns,
        minimized: if name == "Default" {
            vec![Terminal]
        } else {
            vec![]
        },
        hidden: false,
        tabbed: name == "Focus",
        rail: None,
        splits: if name == "Terminal Deck" {
            vec![(Chat, Terminal, false, 0.72), (Chat, Files, true, 0.68)]
        } else {
            vec![]
        },
    })
}

fn custom(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 48
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && !BUILTINS.iter().any(|s| name.eq_ignore_ascii_case(s))
}

impl Layout {
    fn capture(dock: &Dock, name: String) -> Self {
        let mut splits: Vec<_> = dock
            .view
            .sizes
            .iter()
            .filter(|((a, b, _), _)| {
                dock.tiles.items().any(|i| i == *a) && dock.tiles.items().any(|i| i == *b)
            })
            .map(|(&(a, b, axis), &f)| (a, b, axis, f))
            .collect();
        splits.sort_by_key(|&(a, b, axis, _)| (a.title(), b.title(), axis));
        Self {
            name,
            columns: dock.tiles.0.clone(),
            minimized: dock.view.minimized.clone(),
            hidden: dock.view.hidden,
            tabbed: dock.view.tabs,
            rail: dock.view.rail,
            splits,
        }
    }
    fn valid(&self) -> bool {
        let mut seen = Vec::new();
        for column in &self.columns {
            if column.is_empty() {
                return false;
            }
            for &item in column {
                if seen.contains(&item) {
                    return false;
                }
                seen.push(item);
            }
        }
        seen.contains(&Pane::Chat)
            && self.rail.is_none_or(|n| (180.0..=380.).contains(&n))
            && self.minimized.iter().enumerate().all(|(i, item)| {
                item.tool() && seen.contains(item) && !self.minimized[..i].contains(item)
            })
            && self.splits.len() <= 40
            && self.splits.iter().all(|(a, b, _, f)| {
                a != b && seen.contains(a) && seen.contains(b) && *f > 0. && *f < 1.
            })
    }

    fn restore(self, dock: &mut Dock, browser_open: bool) {
        dock.cancel_drag();
        dock.drawer = None;
        dock.closed.clear();
        dock.tiles = Tiles(self.columns);
        dock.focus = Pane::Chat;
        dock.view = layout::View {
            customized: true,
            rail: self.rail,
            hidden: self.hidden,
            tabs: self.tabbed,
            parked: !browser_open && dock.tiles.items().any(|p| p == Pane::Browser),
            minimized: self.minimized,
            sizes: self
                .splits
                .into_iter()
                .map(|(a, b, axis, f)| ((a, b, axis), f))
                .collect(),
            ..Default::default()
        };
    }
}

impl Presets {
    fn load(&mut self, profile: &Path) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Err(error) = self.read(&profile.join(STORAGE))
            && error.kind() != io::ErrorKind::NotFound
        {
            self.notice = "Could not read saved layouts.";
        }
    }
    fn read(&mut self, path: &Path) -> io::Result<()> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let items: Vec<Layout> = serde_json::from_slice(&bytes)?;
        if items.len() > MAX
            || !items.iter().enumerate().all(|(i, p)| {
                p.valid() && custom(&p.name) && items[..i].iter().all(|q| q.name != p.name)
            })
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.names = items;
        Ok(())
    }

    fn publish(&mut self, profile: &Path, next: Vec<Layout>) -> io::Result<()> {
        let path = profile.join(STORAGE);
        if let Ok(info) = fs::symlink_metadata(&path)
            && !info.is_file()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let file = tempfile::NamedTempFile::new_in(profile)?;
        serde_json::to_writer(file.as_file(), &next)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        self.names = next;
        Ok(())
    }
}

impl Desktop {
    pub(in crate::ui) fn layout_names(&mut self) -> Vec<String> {
        self.dock.presets.load(&self.config.data);
        BUILTINS
            .iter()
            .map(|n| (*n).into())
            .chain(self.dock.presets.names.iter().map(|p| p.name.clone()))
            .collect()
    }

    /// Capture the geometry only, using the same plan and split ratios as
    /// the live dock. Never apply the preset or open a pane to preview it.
    pub(in crate::ui) fn layout_preview(&self, name: &str) -> Vec<(Pane, Rect)> {
        let Some(layout) = builtin(name).or_else(|| {
            self.dock
                .presets
                .names
                .iter()
                .find(|p| p.name == name)
                .cloned()
        }) else {
            return vec![];
        };
        let mut tiles = Tiles(layout.columns);
        for column in &mut tiles.0 {
            column
                .retain(|p| *p == Pane::Chat || (!layout.hidden && !layout.minimized.contains(p)));
        }
        tiles.0.retain(|column| !column.is_empty());
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1800.));
        let mut plan = if layout.tabbed {
            tiles.tabbed(canvas, Pane::Chat, true)
        } else {
            tiles.plan(canvas, Pane::Chat, true)
        };
        let sizes = layout
            .splits
            .into_iter()
            .map(|(a, b, axis, value)| ((a, b, axis), value))
            .collect();
        plan.dividers(&sizes);
        let scale =
            emath::RectTransform::from_to(canvas, Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)));
        plan.slots
            .into_iter()
            .map(|(pane, rect)| (pane, scale.transform_rect(rect)))
            .collect()
    }

    pub(in crate::ui) fn apply_layout(&mut self, name: &str) -> bool {
        if self.pinned
            || self.deck.active.is_empty()
            || self.deck.switching.is_some()
            || self.browser_waiting()
            || self.windows.contains(&self.deck.active)
            || self.files.busy()
            || self.files.changes.busy()
            || self.console.confirming()
            || self.file_preview.is_some()
        {
            return false;
        }
        self.dock.presets.load(&self.config.data);
        #[cfg(target_os = "macos")]
        if self.files.changes.reviewing_change() {
            return false;
        }
        let Some(item) = builtin(name).or_else(|| {
            self.dock
                .presets
                .names
                .iter()
                .find(|p| p.name == name)
                .cloned()
        }) else {
            return false;
        };
        let browser = self.web_open();
        self.return_all_panels();
        item.restore(&mut self.dock, browser);
        let has = |pane| self.dock.tiles.items().any(|p| p == pane);
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        {
            self.files.open = has(Pane::Files);
            self.files.changes.open = has(Pane::Changes);
        }
        self.console.open = has(Pane::Terminal);
        #[cfg(any(target_os = "macos", windows))]
        {
            self.browser.open = browser && has(Pane::Browser);
        }
        #[cfg(target_os = "linux")]
        {
            self.dock.view.parked = false;
        }
        self.list_only = false;
        true
    }

    pub(super) fn preset_menu(&mut self, ui: &mut Ui) {
        ui.separator();
        let names = self.layout_names();
        let mut delete = None;
        ScrollArea::vertical().max_height(195.).show(ui, |ui| {
            for (i, name) in names.iter().enumerate() {
                ui.horizontal(|ui| {
                    if i >= BUILTINS.len()
                        && ui
                            .small_button("Delete")
                            .on_hover_text(format!("Delete {name}"))
                            .clicked()
                    {
                        delete = Some(i - BUILTINS.len());
                    }
                    if ui.add(Button::new(name).truncate()).clicked() && self.apply_layout(name) {
                        ui.close();
                    }
                });
            }
        });
        ui.separator();
        let presets = &mut self.dock.presets;
        ui.add(
            TextEdit::singleline(&mut presets.draft)
                .char_limit(48)
                .hint_text("New layout name"),
        );
        let name = presets.draft.trim().to_owned();
        let allowed = custom(&name)
            && presets.names.iter().all(|p| p.name != name)
            && presets.names.len() < MAX;
        let save = ui
            .add_enabled(allowed, Button::new("Save layout"))
            .clicked();
        if save || delete.is_some() {
            let mut next = presets.names.clone();
            if let Some(index) = delete {
                next.remove(index);
            } else {
                next.push(Layout::capture(&self.dock, name));
            }
            let presets = &mut self.dock.presets;
            presets.notice = if presets.publish(&self.config.data, next).is_ok() {
                presets.draft.clear();
                if save {
                    "Layout saved."
                } else {
                    "Layout deleted."
                }
            } else {
                "Could not update saved layouts."
            };
        }
        if !self.dock.presets.notice.is_empty() {
            ui.weak(self.dock.presets.notice);
        }
        ui.weak("Only layout is saved. Browser pages stay closed.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn save_restore_proportions_only_and_park_browser() {
        let dir = tempfile::tempdir().unwrap();
        let mut dock = Dock::default();
        dock.bind("private-owner", &[Pane::Chat], |_| false);
        dock.shown(
            &[Pane::Chat, Pane::Files, Pane::Terminal, Pane::Browser],
            false,
        );
        dock.view
            .sizes
            .insert((Pane::Files, Pane::Terminal, false), 0.55);
        let preset = Layout::capture(&dock, "Work".into());
        Presets::default()
            .publish(dir.path(), vec![preset])
            .unwrap();
        assert!(
            !fs::read_to_string(dir.path().join(STORAGE))
                .unwrap()
                .contains("private-owner")
        );
        let mut loaded = Presets::default();
        loaded.load(dir.path());
        loaded.names.remove(0).restore(&mut dock, false);
        assert_eq!(dock.tiles.0[1], [Pane::Files, Pane::Terminal]);
        assert!(dock.view.parked);
        assert_eq!(dock.view.sizes[&(Pane::Files, Pane::Terminal, false)], 0.55);
        assert!(BUILTINS.iter().all(|name| builtin(name).unwrap().valid()));
    }

    #[test]
    fn refuse_forged_geometry_or_duplicate_owner_slot() {
        let mut item = builtin("Default").unwrap();
        item.columns.push(vec![Pane::Chat]);
        assert!(!item.valid());
        item.columns.pop();
        item.splits
            .push((Pane::Files, Pane::Changes, false, f32::INFINITY));
        assert!(!item.valid());
        assert!(!custom("Default"));
    }
}
