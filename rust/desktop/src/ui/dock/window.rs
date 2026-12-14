use super::*;

pub(super) struct Detached {
    viewport: ViewportId,
    owner: String,
    epoch: u64,
    home: Tiles,
    focus: bool,
    listed: bool,
    #[cfg(feature = "smoke")]
    capture: Option<std::path::PathBuf>,
}

impl Detached {
    fn current(&self, owner: &str, epoch: u64) -> bool {
        self.owner == owner && self.epoch == epoch && epoch > 0
    }

    fn missing(&mut self, present: bool) -> bool {
        self.listed |= present;
        self.listed && !present
    }
}

impl Dock {
    pub(super) fn detach_details(&mut self, owner: &str, epoch: u64) {
        if self.detached.is_some()
            || self.dragging()
            || !self.visible(Pane::Details)
            || owner.is_empty()
            || epoch == 0
        {
            return;
        }
        self.detached = Some(Detached {
            viewport: ViewportId::from_hash_of(("inspector", uuid::Uuid::new_v4())),
            owner: owner.to_owned(),
            epoch,
            home: self.tiles.clone(),
            focus: true,
            listed: false,
            #[cfg(feature = "smoke")]
            capture: None,
        });
        self.visible.retain(|(item, _)| *item != Pane::Details);
        self.focus = Pane::Chat;
    }

    fn redock(&mut self) {
        let Some(window) = self.detached.take() else {
            return;
        };
        self.cancel_drag();
        let mut collapsed = window.home.clone();
        let others: Vec<_> = collapsed.items().filter(|p| *p != Pane::Details).collect();
        collapsed.sync(&others, &mut self.focus);
        if self.tiles == collapsed {
            self.tiles = window.home;
        }
        self.focus = Pane::Details;
    }
}

impl Desktop {
    pub(super) fn can_detach_details(&self, ctx: &Context) -> bool {
        !self.pinned
            && self.config.runtime == Runtime::Native
            && !ctx.embed_viewports()
            && self.inspector
            && self.dock.detached.is_none()
            && !self.dock.dragging()
            && self.deck.ready()
            && !self.windows.contains(&self.deck.active)
            && !self.tools.confirming()
            && self.continuity.reviewing().is_none()
    }

    pub(in crate::ui) fn details_detached(&self) -> bool {
        self.dock.detached.is_some()
    }

    pub(in crate::ui) fn details_visible(&self) -> bool {
        self.inspector
            && (self.dock.visible(Pane::Details)
                || self.dock.detached.as_ref().is_some_and(|window| {
                    window.current(&self.deck.active, self.deck.epoch)
                        && !self.windows.contains(&self.deck.active)
                }))
    }

    pub(in crate::ui) fn focus_details_window(&mut self) -> bool {
        if let Some(window) = &mut self.dock.detached {
            window.focus = true;
            true
        } else {
            false
        }
    }

    pub(in crate::ui) fn check_details_window(&mut self, ctx: &Context) {
        let Some(window) = &mut self.dock.detached else {
            return;
        };
        let listed = ctx.input(|i| i.raw.viewports.contains_key(&window.viewport));
        if !self.inspector
            || self.pinned
            || ctx.embed_viewports()
            || !window.current(&self.deck.active, self.deck.epoch)
            || self.windows.contains(&self.deck.active)
            || window.missing(listed)
        {
            self.dock.redock();
        }
    }

    pub(in crate::ui) fn show_details_window(&mut self, ctx: &Context, blocked: bool) {
        let Some(window) = &mut self.dock.detached else {
            return;
        };
        let id = window.viewport;
        let focus = std::mem::take(&mut window.focus);
        let owner = self.owner_caption();
        let builder = ViewportBuilder::default()
            .with_title("Conversation details · VARIANT-1")
            .with_inner_size([430., 650.])
            .with_min_inner_size([330., 340.]);
        let blocked = blocked
            || self.settings.open
            || self.tasks.open
            || self.deck.library.edit.is_some()
            || self.dictating()
            || self.attachments.reviewing()
            || self.menu
            || self.list_only
            || self.dock.dragging()
            || self.deck.switching.is_some()
            || self.windows.contains(&self.deck.active)
            || !self.deck.current().is_some_and(|c| c.loaded);
        let dock = ctx.show_viewport_immediate(id, builder, |ui, class| {
            if class != ViewportClass::Immediate {
                return true;
            }
            let ctx = ui.ctx().clone();
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                return true;
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::W)) {
                return true;
            }
            if focus {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            let style = ui.style_mut();
            style
                .text_styles
                .insert(TextStyle::Heading, FontId::proportional(15.));
            style.spacing.item_spacing = vec2(7., 6.);
            style.spacing.button_padding = vec2(8., 4.);
            style.visuals.selection.bg_fill = Color32::from_rgb(46, 55, 63);
            let widgets = &mut style.visuals.widgets;
            for variant in [
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
                &mut widgets.open,
            ] {
                variant.corner_radius = CornerRadius::same(2);
            }
            let rect = ui.max_rect();
            let bar = Rect::from_min_size(rect.min, vec2(rect.width(), 37.));
            ui.painter().rect_filled(rect, 0., PANEL);
            ui.painter().hline(bar.x_range(), bar.bottom(), (1., EDGE));
            let button = Rect::from_center_size(bar.right_center() - vec2(58., 0.), vec2(96., 25.));
            fit(
                ui.painter(),
                Rect::from_min_max(
                    bar.min + vec2(14., 0.),
                    pos2(button.left() - 10., bar.bottom()),
                ),
                &owner,
                13.,
                PAPER,
            );
            let back = ui.put(button, Button::new("Dock details").corner_radius(2.));
            self.manager.watch("Dock details", &back);
            if back.clicked() {
                return true;
            }
            if blocked {
                ui.disable()
            }
            self.details(ui, Rect::from_min_max(bar.left_bottom(), rect.max));
            #[cfg(feature = "smoke")]
            if let Some(path) = self.dock.detached.as_mut().and_then(|d| d.capture.take()) {
                ctx.request_screenshot(move |pixels| {
                    image::save_buffer(
                        path,
                        pixels.as_raw(),
                        pixels.width() as u32,
                        pixels.height() as u32,
                        image::ColorType::Rgba8,
                    )
                    .expect("capture fixture details");
                });
            }
            false
        });
        if dock {
            self.dock.redock();
            self.list_only = false;
            ctx.request_repaint();
        }
    }
}

#[cfg(feature = "smoke")]
impl Desktop {
    pub(crate) fn details_viewport(&self) -> Option<ViewportId> {
        self.dock.detached.as_ref().map(|d| d.viewport)
    }
    pub(crate) fn details_docked(&self) -> bool {
        self.dock.visible(Pane::Details)
    }
    pub(crate) fn queue_selected(&self) -> bool {
        self.inspector_tab == turns::Tab::Queue
    }
    pub(crate) fn capture_details(&mut self, path: std::path::PathBuf) {
        self.dock.detached.as_mut().unwrap().capture = Some(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn layout() -> Dock {
        let mut dock = Dock::default();
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1300., 900.));
        dock.tiles.sync(
            &[Pane::Chat, Pane::Details, Pane::Terminal],
            &mut dock.focus,
        );
        let plan = dock.tiles.plan(area, Pane::Chat, false);
        let terminal = plan.slots[2].1;
        let above = terminal.center_top() + vec2(0., 5.);
        dock.tiles = plan.proposal(area, Pane::Details, above).unwrap().0;
        dock.visible = dock.tiles.plan(area, Pane::Chat, false).slots;
        dock
    }

    #[test]
    fn details_detach_only_once_and_restore_their_stack() {
        let mut dock = layout();
        let home = dock.tiles.clone();
        dock.detach_details("first", 3);
        let id = dock.detached.as_ref().unwrap().viewport;
        assert!(!dock.visible(Pane::Details));
        dock.tiles
            .sync(&[Pane::Chat, Pane::Terminal], &mut dock.focus);
        dock.detach_details("other", 4);
        assert_eq!(dock.detached.as_ref().unwrap().viewport, id);
        dock.redock();
        dock.redock();
        assert!(dock.detached.is_none() && dock.tiles == home);
        assert_eq!(dock.focus, Pane::Details);
    }

    #[test]
    fn changed_layout_keeps_its_new_panels_and_one_copy_of_details() {
        let mut dock = layout();
        dock.detach_details("first", 3);
        dock.tiles.sync(&[Pane::Chat, Pane::Files], &mut dock.focus);
        dock.redock();
        dock.tiles
            .sync(&[Pane::Chat, Pane::Files, Pane::Details], &mut dock.focus);
        assert_eq!(
            dock.tiles.items().collect::<Vec<_>>(),
            [Pane::Chat, Pane::Files, Pane::Details]
        );
    }

    #[test]
    fn owner_change_and_lost_viewports_end_the_detached_view() {
        let mut dock = layout();
        dock.detach_details("", 3);
        dock.detach_details("first", 0);
        assert!(dock.detached.is_none());
        dock.detach_details("first", 3);
        let w = dock.detached.as_mut().unwrap();
        assert!(w.current("first", 3) && !w.current("other", 3) && !w.current("first", 4));
        assert!(!w.missing(false) && !w.missing(true) && !w.missing(true) && w.missing(false));
    }
}
