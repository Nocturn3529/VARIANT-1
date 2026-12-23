use super::*;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct View {
    pub(super) hidden: bool,
    pub(super) customized: bool,
    pub(super) minimized: Vec<Pane>,
    pub(super) zoom: Option<Pane>,
    pub(super) tabs: bool,
    pub(super) sizes: HashMap<(Pane, Pane, bool), f32>,
}

pub(super) struct Saved {
    tiles: Tiles,
    focus: Pane,
    view: View,
}

impl Dock {
    pub(in crate::ui) fn follow_folder(&mut self, owner: &str) {
        self.show_folder = Some(owner.to_owned());
    }

    fn bind(&mut self, owner: &str) -> Option<Vec<Pane>> {
        if self.owner == owner || owner.is_empty() {
            return None;
        }
        self.cancel_drag();
        self.visible.clear();
        let next = self.layouts.remove(owner);
        let old = std::mem::replace(&mut self.owner, owner.to_owned());
        if !old.is_empty() && self.view.customized {
            self.layouts.insert(
                old,
                Saved {
                    tiles: self.tiles.clone(),
                    focus: self.focus,
                    view: std::mem::take(&mut self.view),
                },
            );
        }
        let next = next?;
        self.tiles = next.tiles;
        self.focus = next.focus;
        self.view = next.view;
        Some(self.tiles.items().collect())
    }

    pub(in crate::ui) fn reveal(&mut self, pane: Pane) {
        self.view.customized = true;
        self.view.zoom = None;
        self.focus = pane;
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
            .view
            .zoom
            .is_some_and(|p| !open.contains(&p) || keep_chat)
        {
            self.view.zoom = None;
        }
        let mut result = self.tiles.clone();
        let visible: Vec<_> = self
            .tiles
            .items()
            .filter(|p| (!p.tool() || !self.view.hidden) && !self.view.minimized.contains(p))
            .collect();
        let mut focus = self.focus;
        result.sync(&visible, &mut focus);
        result
    }

    pub(super) fn plan(&self, tiles: &Tiles, area: Rect, keep_chat: bool) -> Plan {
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
        if self.view.zoom.is_some() {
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
        let natural = if self.files_open()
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
            .rail
            .unwrap_or(natural)
            .clamp(180., (width - 510.).clamp(180., 380.))
    }

    pub(in crate::ui) fn history_resize(&mut self, ui: &mut Ui, area: Rect) {
        let grip = Rect::from_center_size(area.right_center(), vec2(6., area.height()));
        let hit = ui
            .interact(grip, Id::unique("history width"), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        if hit.double_clicked() {
            self.dock.rail = None;
            ui.ctx().request_repaint();
        } else if hit.dragged()
            && let Some(p) = hit.interact_pointer_pos()
        {
            self.dock.rail = Some((p.x - area.left()).clamp(180., 380.));
            ui.ctx().request_repaint();
        }
        if hit.hovered() || hit.dragged() {
            ui.painter()
                .vline(area.right(), area.y_range(), (2., MUTED));
        }
    }

    pub(in crate::ui) fn bind_workbench(&mut self) {
        if let Some(open) = self.dock.bind(&self.deck.active) {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            {
                self.files.open = open.contains(&Pane::Files);
                self.files.changes.open = open.contains(&Pane::Changes);
            }
            #[cfg(any(target_os = "macos", windows))]
            {
                self.browser.open = open.contains(&Pane::Browser);
            }
            self.console.open = open.contains(&Pane::Terminal);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if self.dock.show_folder.is_some()
            && self.deck.library.edit.as_ref().is_none_or(|e| !e.busy())
            && self.dock.show_folder.take().as_deref() == Some(self.deck.active.as_str())
            && self.deck.library.edit.is_none()
            && self.deck.ready()
            && self.deck.sessions.iter().any(|s| {
                s.id == self.deck.active && self.deck.local_project(s) && !s.root.is_empty()
            })
        {
            self.files.open = true;
            self.dock.reveal(Pane::Files);
            self.list_only = false;
        }
    }

    pub(in crate::ui) fn right_visible(&self) -> bool {
        !self.dock.view.hidden
            && (self.files_open() || self.changes_open() || self.web_open() || self.console.open)
    }

    pub(in crate::ui) fn toggle_right(&mut self) {
        let hide = self.right_visible() && !self.list_only;
        self.menu = false;
        self.list_only = false;
        self.dock.cancel_drag();
        self.dock.restore_zoom();
        self.dock.view.customized = true;
        self.dock.view.hidden = hide;
        if !hide && !self.right_visible() {
            self.toggle_pane(Pane::Files);
        }
    }

    pub(in crate::ui) fn layout_menu(&mut self, ui: &mut Ui) {
        ui.set_width(200.);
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
        ui.separator();
        if ui.button("Reset panel layout").clicked() {
            self.dock.cancel_drag();
            self.dock.rail = None;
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
    dock.bind("first");
    dock.reveal(Pane::Files);
    dock.view.minimized.push(Pane::Files);
    dock.view.hidden = true;
    let masked = dock.shown(&open, false);
    assert_eq!(masked.items().collect::<Vec<_>>(), [Pane::Chat]);
    dock.bind("second");
    dock.reveal(Pane::Terminal);
    dock.shown(&[Pane::Chat, Pane::Terminal], false);
    assert!(!dock.view.hidden);
    assert_eq!(dock.bind("first").unwrap(), open);
    assert!(dock.view.hidden);
    dock.view.hidden = false;
    let restored = dock.shown(&open, false);
    assert_eq!(
        restored.items().collect::<Vec<_>>(),
        [Pane::Chat, Pane::Browser]
    );
    dock.reveal(Pane::Files);
    assert_eq!(dock.shown(&open, false).items().collect::<Vec<_>>(), open);
}
