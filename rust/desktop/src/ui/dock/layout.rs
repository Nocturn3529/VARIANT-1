use super::*;
use std::collections::HashMap;

const RECENT_LAYOUTS: usize = 64;

#[derive(Default)]
pub(super) struct View {
    pub(super) rail: Option<f32>,
    pub(super) parked: bool,
    pub(super) hidden: bool,
    pub(super) customized: bool,
    pub(super) minimized: Vec<Pane>,
    pub(super) zoom: Option<Pane>,
    pub(super) tabs: bool,
    pub(super) sizes: HashMap<(Pane, Pane, bool), f32>,
}

#[derive(Default)]
pub(super) struct Saved {
    tiles: Tiles,
    focus: Pane,
    view: View,
}

impl Dock {
    pub(in crate::ui) fn set_viewport(&mut self, width: f32) {
        let narrow = width <= 830.;
        if narrow != self.narrow {
            self.narrow = narrow;
            self.drawer = None;
            self.visible.clear();
            self.cancel_drag();
        }
    }

    fn tools_masked(&self) -> bool {
        self.view.hidden || (self.narrow && self.drawer.is_none())
    }

    pub(in crate::ui) fn follow_folder(&mut self, owner: &str) {
        self.show_folder = Some(owner.to_owned());
    }

    pub(super) fn bind(
        &mut self,
        owner: &str,
        open: &[Pane],
        locked: impl Fn(&str) -> bool,
    ) -> Vec<Pane> {
        self.cancel_drag();
        self.floating.clear();
        #[cfg(target_os = "macos")]
        {
            self.folders = Default::default();
        }
        self.drawer = None;
        self.closed.clear();
        self.visible.clear();
        let next = self
            .layouts
            .iter()
            .position(|(id, _)| id == owner)
            .and_then(|i| self.layouts.remove(i))
            .map(|(_, layout)| layout)
            .unwrap_or_default();
        // A header close or a programmatic reveal may have changed the open
        // flags since the previous frame drew its tiles.
        self.tiles.sync(open, &mut self.focus);
        let old = std::mem::replace(&mut self.owner, owner.to_owned());
        let saved = Saved {
            tiles: std::mem::replace(&mut self.tiles, next.tiles),
            focus: std::mem::replace(&mut self.focus, next.focus),
            view: std::mem::replace(&mut self.view, next.view),
        };
        if !old.is_empty()
            && (saved.view.customized || saved.view.rail.is_some() || open.iter().any(|p| p.tool()))
        {
            self.layouts.push_front((old, saved));
        }
        if self.layouts.len() > RECENT_LAYOUTS {
            let mut rank = 0;
            self.layouts.retain(|(id, _)| {
                rank += 1;
                rank <= RECENT_LAYOUTS || locked(id)
            });
        }
        self.tiles.items().collect()
    }

    pub(in crate::ui) fn forget_chats(&mut self, affected: &[String]) {
        self.layouts.retain(|(id, _)| !affected.contains(id));
        if self
            .show_folder
            .as_ref()
            .is_some_and(|id| affected.contains(id))
        {
            self.show_folder = None;
        }
    }

    pub(in crate::ui) fn reveal(&mut self, pane: Pane) {
        if self.focus_window(pane) {
            return;
        }
        self.view.customized = true;
        self.view.zoom = None;
        self.focus = pane;
        self.drawer = (self.narrow && pane.tool()).then_some(pane);
        self.view.minimized.retain(|p| *p != pane);
        if pane.tool() {
            self.view.hidden = false;
        }
    }

    pub(in crate::ui) fn restore_zoom(&mut self) -> bool {
        self.view.zoom.take().is_some()
    }

    pub(super) fn shown(&mut self, open: &[Pane], keep_chat: bool) -> Tiles {
        self.tiles.sync(open, &mut self.focus);
        self.view.minimized.retain(|p| open.contains(p));
        if self
            .drawer
            .is_some_and(|p| !open.contains(&p) || self.view.minimized.contains(&p))
        {
            self.drawer = None;
        }
        if self
            .view
            .zoom
            .is_some_and(|p| !open.contains(&p) || self.detached(p) || keep_chat)
        {
            self.view.zoom = None;
        }
        let mut result = self.tiles.clone();
        let visible: Vec<_> = self
            .tiles
            .items()
            .filter(|p| {
                !self.detached(*p)
                    && (!p.tool() || !self.view.hidden)
                    && !self.view.minimized.contains(p)
            })
            .collect();
        let mut focus = self.focus;
        result.sync(&visible, &mut focus);
        result
    }

    pub(super) fn plan(&self, tiles: &Tiles, area: Rect, keep_chat: bool) -> Plan {
        if self.narrow && (self.tools_masked() || self.view.zoom.is_none()) {
            return tiles.narrow(area, self.drawer, keep_chat);
        }
        if let Some(pane) = self.view.zoom {
            return Plan {
                tiles: tiles.clone(),
                slots: vec![(pane, area)],
                tabs: Vec::new(),
            };
        }
        let focus = if tiles.items().any(|p| p == self.focus) {
            self.focus
        } else {
            Pane::Chat
        };
        if self.view.tabs {
            tiles.tabbed(area, focus, keep_chat)
        } else {
            tiles.plan(area, focus, keep_chat)
        }
    }

    pub(super) fn shelf(&mut self, ui: &mut Ui, area: &mut Rect) {
        if self.view.zoom.is_some() || self.tools_masked() {
            return;
        }
        let items: Vec<_> = self
            .view
            .minimized
            .iter()
            .copied()
            .filter(|p| !p.tool() || !self.view.hidden)
            .collect();
        if items.is_empty() {
            return;
        }
        let r = Rect::from_min_size(
            area.left_bottom() - vec2(0., HEADER),
            vec2(area.width(), HEADER),
        );
        area.max.y = r.top();
        ui.painter().hline(r.x_range(), r.top(), (1., EDGE));
        let width = (r.width() / items.len() as f32).min(114.);
        for (i, pane) in items.into_iter().enumerate() {
            let tab = Rect::from_min_size(r.min + vec2(i as f32 * width, 0.), vec2(width, HEADER));
            let name = format!("Restore {}", pane.label());
            let hit = tab_button(ui, tab, pane, &name, false);
            if hit.clicked() {
                self.reveal(pane);
                ui.ctx().request_repaint();
            }
        }
    }
}

pub(super) fn tab_button(
    ui: &mut Ui,
    rect: Rect,
    pane: Pane,
    label: &str,
    selected: bool,
) -> Response {
    let hit = ui
        .interact(rect, ui.make_persistent_id(label), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, hit.enabled(), label));
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if hit.hovered() || hit.has_focus() {
        p.rect_filled(rect.shrink(2.), 0., RAISED);
    }
    let color = if selected { PAPER } else { SECONDARY };
    symbol(&p, rect.left_center() + vec2(16., 0.), pane.icon(), color);
    if rect.width() > 55. {
        fit(
            &p,
            Rect::from_min_max(rect.min + vec2(30., 0.), rect.max - vec2(3., 0.)),
            pane.label(),
            11.5,
            color,
        );
    }
    if selected {
        p.hline(rect.shrink(8.).x_range(), rect.bottom() - 1., (2., PAPER));
    }
    hit.on_hover_text(label)
}

impl Desktop {
    pub(in crate::ui) fn history_width(&self, width: f32) -> f32 {
        let natural = if self.dock.floating.is_empty()
            && self.files_open()
            && self.web_open()
            && self.changes_open()
            && !self.dock.view.hidden
            && !self.dock.view.tabs
            && self.dock.view.zoom.is_none()
            && self.dock.view.minimized.is_empty()
            && !self.console.open
        {
            (width - 1060.).clamp(180., 237.)
        } else {
            237.
        };
        self.dock
            .view
            .rail
            .unwrap_or(natural)
            .clamp(180., (width - 510.).clamp(180., 380.))
    }

    pub(in crate::ui) fn history_resize(&mut self, ui: &mut Ui, area: Rect) {
        let grip = Rect::from_center_size(area.right_center(), vec2(6., area.height()));
        let id = Id::unique(("history width", &self.deck.active, self.deck.epoch));
        let hit = ui
            .interact(grip, id, Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        if hit.double_clicked() {
            self.dock.view.rail = None;
            ui.ctx().request_repaint();
        } else if hit.dragged()
            && let Some(p) = hit.interact_pointer_pos()
        {
            self.dock.view.rail = Some((p.x - area.left()).clamp(180., 380.));
            ui.ctx().request_repaint();
        }
        if hit.hovered() || hit.dragged() {
            ui.painter()
                .vline(area.right(), area.y_range(), (2., MUTED));
        }
    }

    pub(in crate::ui) fn bind_workbench(&mut self) {
        self.reconcile_panel_windows();
        if self.dock.owner != self.deck.active {
            let previous = self.open_panes();
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            let locked = |id: &str| self.files.locked(id);
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            let locked = |_: &str| false;
            let open = self.dock.bind(&self.deck.active, &previous, locked);
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            {
                self.file_preview = None;
                self.files.changes.poll(None, self.deck.epoch);
                self.files.open = open.contains(&Pane::Files);
                self.files.changes.open = open.contains(&Pane::Changes);
            }
            #[cfg(any(target_os = "macos", windows))]
            {
                self.browser.open = open.contains(&Pane::Browser) && !self.dock.view.parked;
            }
            self.console.open = open.contains(&Pane::Terminal);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if (self.dock.show_folder.as_deref() == Some(self.deck.active.as_str())
            || !self.dock.view.customized)
            && !self.pinned
            && !self.windows.contains(&self.deck.active)
            && self.deck.library.edit.is_none()
            && self.deck.ready()
            && self.deck.sessions.iter().any(|s| {
                s.id == self.deck.active && self.deck.local_project(s) && !s.root.is_empty()
            })
        {
            let explicit = self.dock.show_folder.as_ref() == Some(&self.deck.active);
            self.files.open = true;
            self.dock.reveal(Pane::Files);
            if explicit {
                self.dock.show_folder = None;
                self.list_only = false;
            } else {
                // A project resolving in the background should not pull a
                // drawer in front of a chat in a compact window.
                self.dock.drawer = None;
            }
        }
    }

    fn docked_tools(&self) -> impl Iterator<Item = Pane> + '_ {
        self.open_panes()
            .into_iter()
            .filter(|p| p.tool() && !self.dock.detached(*p))
    }

    pub(in crate::ui) fn right_visible(&self) -> bool {
        !self.dock.tools_masked() && self.docked_tools().next().is_some()
    }

    pub(in crate::ui) fn toggle_right(&mut self) {
        let hide = self.right_visible() && !self.list_only;
        self.menu = false;
        self.list_only = false;
        self.dock.cancel_drag();
        self.dock.restore_zoom();
        self.dock.view.customized = true;
        self.dock.view.hidden = hide;
        if hide {
            self.dock.drawer = None;
        } else {
            let first = self.docked_tools().next();
            if let Some(pane) = first {
                if self.dock.narrow {
                    let focus = self.dock.focus;
                    let restore = self.docked_tools().find(|p| *p == focus).unwrap_or(pane);
                    self.dock.reveal(restore);
                }
            } else if self.dock.detached(Pane::Files) {
                self.return_panel(Pane::Files, true);
            } else {
                self.set_pane(Pane::Files, true);
            }
        }
    }

    pub(in crate::ui) fn layout_menu(&mut self, ui: &mut Ui) {
        ui.set_width(235.);
        ui.weak("Workbench layout");
        for (tabs, name) in [(false, "Split panels"), (true, "Tabbed panels")] {
            if ui
                .selectable_label(self.dock.view.tabs == tabs, name)
                .clicked()
            {
                self.dock.cancel_drag();
                self.dock.restore_zoom();
                self.dock.view.customized = true;
                self.dock.view.tabs = tabs;
                ui.close();
            }
        }
        self.preset_menu(ui);
        ui.separator();
        if ui.button("Reset panel layout").clicked() {
            self.return_all_panels();
            self.dock.cancel_drag();
            self.dock.drawer = None;
            self.dock.tiles = Tiles::default();
            self.dock.view = View {
                customized: true,
                ..View::default()
            };
            self.list_only = false;
            ui.close();
        }
    }
}

#[test]
fn visibility_is_per_conversation_and_minimization_keeps_the_tool() {
    let mut dock = Dock::default();
    let open = [Pane::Chat, Pane::Files, Pane::Browser];
    dock.bind("first", &[Pane::Chat], |_| false);
    dock.reveal(Pane::Files);
    dock.view.minimized.push(Pane::Files);
    dock.view.hidden = true;
    dock.view.tabs = true;
    dock.view.rail = Some(308.);
    let divider = (Pane::Chat, Pane::Files, true);
    dock.view.sizes.insert(divider, 0.6);
    let masked = dock.shown(&open, false);
    assert_eq!(masked.items().collect::<Vec<_>>(), [Pane::Chat]);
    assert_eq!(dock.bind("second", &open, |_| false), [Pane::Chat]);
    assert_eq!(dock.focus, Pane::Chat);
    assert!(!dock.view.hidden && dock.view.minimized.is_empty());
    assert!(!dock.view.tabs && dock.view.rail.is_none() && dock.view.sizes.is_empty());
    assert_eq!(dock.tiles, Tiles::default());
    dock.reveal(Pane::Terminal);
    dock.shown(&[Pane::Chat, Pane::Terminal], false);
    assert!(!dock.view.hidden);
    assert_eq!(
        dock.bind("first", &[Pane::Chat, Pane::Terminal], |_| false),
        open
    );
    assert!(dock.view.hidden);
    assert!(dock.view.tabs);
    assert_eq!(dock.view.rail, Some(308.));
    assert_eq!(dock.view.sizes.get(&divider), Some(&0.6));
    dock.view.hidden = false;
    let restored = dock.shown(&open, false);
    assert_eq!(
        restored.items().collect::<Vec<_>>(),
        [Pane::Chat, Pane::Browser]
    );
    dock.reveal(Pane::Files);
    assert_eq!(dock.shown(&open, false).items().collect::<Vec<_>>(), open);
}

#[test]
fn switching_before_the_next_paint_saves_open_flags_and_resets_transient_state() {
    let mut dock = Dock::default();
    dock.bind("a", &[Pane::Chat], |_| false);
    dock.shown(&[Pane::Chat, Pane::Files, Pane::Changes], false);
    dock.reveal(Pane::Files);
    dock.view.zoom = Some(Pane::Files);
    dock.visible.push((Pane::Files, Rect::EVERYTHING));
    dock.preview = Some(Rect::EVERYTHING);
    // Changes was closed from its header after the previous layout pass.
    let open = [Pane::Chat, Pane::Files];
    assert_eq!(dock.bind("b", &open, |_| false), [Pane::Chat]);
    assert!(dock.preview.is_none() && dock.visible.is_empty() && dock.view.zoom.is_none());
    // Programmatic opens can bypass the layout customization controls.
    let other = [Pane::Chat, Pane::Browser];
    assert_eq!(dock.bind("a", &other, |_| false), open);
    assert_eq!(dock.view.zoom, Some(Pane::Files));
    assert_eq!(dock.focus, Pane::Files);
    assert_eq!(dock.bind("b", &open, |_| false), other);
    assert_eq!(dock.bind("", &other, |_| false), [Pane::Chat]);
    assert_eq!(dock.bind("fresh", &open, |_| false), [Pane::Chat]);
}

#[test]
fn recent_layouts_keep_locked_owners_and_retire_deleted_branches() {
    let mut dock = Dock::default();
    let open = [Pane::Chat, Pane::Files];
    let locked = |id: &str| matches!(id, "draft" | "pending");
    dock.bind("draft", &[Pane::Chat], locked);
    dock.view.hidden = true;
    dock.bind("pending", &open, locked);
    for i in 0..=RECENT_LAYOUTS {
        dock.bind(&i.to_string(), &open, locked);
    }
    assert_eq!(dock.layouts.len(), RECENT_LAYOUTS + 2);
    assert_eq!(dock.bind("draft", &open, locked), open);
    assert!(dock.view.hidden);
    assert_eq!(dock.bind("0", &open, locked), [Pane::Chat]);
    assert_eq!(dock.bind("pending", &[Pane::Chat], locked), open);
    dock.follow_folder("pending");
    dock.bind("", &open, locked);
    dock.forget_chats(&["pending".into(), "draft".into()]);
    assert!(dock.show_folder.is_none());
    assert_eq!(dock.bind("draft", &[Pane::Chat], locked), [Pane::Chat]);
    assert_eq!(dock.bind("pending", &[Pane::Chat], locked), [Pane::Chat]);
    assert!(dock.layouts.len() <= RECENT_LAYOUTS);
}

#[cfg(test)]
fn resize(dock: &mut Dock, width: f32, open: &[Pane]) -> Plan {
    dock.set_viewport(width);
    let shown = dock.shown(open, false);
    dock.plan(
        &shown,
        Rect::from_min_size(pos2(0., 36.), vec2(width, 770.)),
        false,
    )
}

#[test]
fn narrow_window_masks_all_tools_without_changing_the_wide_grids() {
    use Pane::*;
    for tool in [Files, Changes, Browser, Terminal] {
        let open = [Chat, tool];
        let mut dock = Dock::default();
        dock.bind("owner", &[Chat], |_| false);
        dock.reveal(tool);
        let wide = resize(&mut dock, 1400., &open);
        let original = dock.tiles.clone();
        for width in [1160., 831.] {
            let plan = resize(&mut dock, width, &open);
            assert!(plan.slots.iter().any(|(p, _)| *p == Chat));
            assert!(plan.slots.iter().any(|(p, _)| *p == tool));
        }
        for width in [830., 760.] {
            let plan = resize(&mut dock, width, &open);
            assert!(plan.tabs.is_empty());
            assert_eq!(
                plan.slots,
                [(Chat, Rect::from_min_size(pos2(0., 36.), vec2(width, 770.)))]
            );
            assert!(dock.tools_masked() && !dock.view.hidden);
            assert_eq!(dock.tiles, original);
        }
        assert_eq!(resize(&mut dock, 1400., &open).slots, wide.slots);
        assert!(!dock.tools_masked());
        dock.view.hidden = true;
        for width in [760., 1160., 1400.] {
            let plan = resize(&mut dock, width, &open);
            assert_eq!(plan.slots.len(), 1);
            assert_eq!(plan.slots[0].0, Chat);
            assert!(dock.view.hidden);
        }
    }
}

#[test]
fn explicit_compact_reveal_is_owner_local_with_tabs_only_when_too_small() {
    use Pane::*;
    let open = [Chat, Files, Changes, Browser, Terminal];
    let mut dock = Dock::default();
    dock.bind("first", &[Chat], |_| false);
    let before = resize(&mut dock, 1400., &open);
    let masked = resize(&mut dock, 760., &open);
    assert_eq!(masked.slots.len(), 1);
    for tool in [Files, Changes, Browser, Terminal] {
        dock.reveal(tool);
        let plan = resize(&mut dock, 760., &open);
        assert_eq!(plan.slots.len(), 2);
        assert_eq!(plan.slots[0].0, Chat);
        assert_eq!(plan.slots[1].0, tool);
        assert_eq!(plan.slots[1].1.width(), 360.);
        assert_eq!(plan.slots[0].1.right(), plan.slots[1].1.left());
    }
    dock.reveal(Chat);
    let compact = resize(&mut dock, 510., &open);
    assert_eq!(compact.slots[0].0, Chat);
    for pane in [Files, Browser, Chat] {
        assert!(compact.tabs.contains(&pane));
        dock.reveal(pane);
        let selected = resize(&mut dock, 510., &open);
        assert_eq!(selected.slots.len(), 1);
        assert_eq!(selected.slots[0].0, pane);
    }
    dock.reveal(Browser);
    dock.bind("second", &open, |_| false);
    assert!(dock.tools_masked());
    dock.bind("first", &[Chat], |_| false);
    assert!(dock.tools_masked());
    assert_eq!(resize(&mut dock, 1400., &open).slots, before.slots);
}
