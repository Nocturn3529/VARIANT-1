use super::*;
use crate::ui::{footer, windows};

pub(super) struct PanelWindow {
    pane: Pane,
    epoch: u64,
    id: ViewportId,
    focus: bool,
    listed: bool,
    pinned: bool,
    #[cfg(target_os = "macos")]
    parent: Option<objc2::rc::Weak<objc2_app_kit::NSView>>,
}

impl PanelWindow {
    fn new(pane: Pane, epoch: u64) -> Self {
        Self {
            pane,
            epoch,
            id: ViewportId::from_hash_of(("workbench", pane, uuid::Uuid::new_v4())),
            focus: true,
            listed: false,
            pinned: false,
            #[cfg(target_os = "macos")]
            parent: None,
        }
    }

    fn title(&self) -> String {
        // An immediate viewport has no eframe::Frame of its own. Identify the
        // new child once, before giving it a user-visible Window menu title.
        #[cfg(target_os = "macos")]
        if self.pane == Pane::Browser && self.parent.is_none() {
            return format!("Browser · VARIANT-1 · {:016x}", self.id.0.value());
        }
        format!("{} · VARIANT-1", self.pane.label())
    }

    #[cfg(target_os = "macos")]
    fn browser_parent(&mut self) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
        use objc2::{MainThreadMarker, rc::Weak};
        use objc2_app_kit::NSApplication;
        if let Some(parent) = &self.parent {
            return parent.load().filter(|view| view.window().is_some());
        }
        let title = self.title();
        let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
        let windows = app.windows();
        let mut matches = windows.iter().filter(|w| w.title().to_string() == title);
        let window = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let view = window.contentView()?;
        self.parent = Some(Weak::new(&view));
        Some(view)
    }

    fn level(&self) -> WindowLevel {
        if self.pinned {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        }
    }

    fn builder(&self) -> ViewportBuilder {
        let (width, height) = match self.pane {
            Pane::Browser => (832., 624.),
            Pane::Terminal => (780., 496.),
            Pane::Files => (620., 690.),
            _ => (720., 640.),
        };
        windows::utility_viewport(
            ViewportBuilder::default()
                .with_title(self.title())
                .with_inner_size([width, height])
                .with_min_inner_size([370., 320.])
                .with_window_level(self.level()),
        )
    }

    fn header(&mut self, ui: &mut Ui, owner: &str, manager: &mut sidebar::Manager) -> bool {
        let (top, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.), Sense::hover());
        let x = if cfg!(target_os = "macos") { 82. } else { 10. };
        let area = Rect::from_min_max(top.min + vec2(x, 0.), top.max - vec2(95., 0.));
        windows::drag_title(ui, area);
        let p = ui.painter();
        fit_font(
            p,
            area.with_max_y(area.center().y),
            self.pane.label(),
            semibold(12.),
            PAPER,
        );
        fit(p, area.with_min_y(area.center().y - 2.), owner, 11.5, MUTED);
        let pin = Rect::from_min_size(top.right_top() - vec2(36., 0.), vec2(36., 33.));
        let dock = Rect::from_min_size(pin.left_top() - vec2(52., 0.), vec2(52., 33.));
        let dock = footer::chrome_button(ui, dock, "Dock", false, true)
            .on_hover_text("Return to the main window");
        manager.watch(&format!("Return {}", self.pane.label()), &dock);
        let pin = footer::chrome_button(ui, pin, "Pin", self.pinned, true).on_hover_text(
            if self.pinned {
                "Stop keeping this window on top"
            } else {
                "Keep this window on top"
            },
        );
        manager.watch(&format!("Pin {}", self.pane.label()), &pin);
        if pin.clicked() {
            self.pinned = !self.pinned;
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::WindowLevel(self.level()));
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
        dock.clicked()
    }
}

impl Dock {
    pub(in crate::ui) fn detached(&self, pane: Pane) -> bool {
        self.floating.iter().any(|w| w.pane == pane)
    }

    pub(in crate::ui) fn terminal_focused(&self, ctx: &Context) -> bool {
        let window = self.floating.iter().find(|w| w.pane == Pane::Terminal);
        ctx.input(|i| match window {
            None => i.focused,
            Some(w) => i.raw.viewports.get(&w.id).and_then(|v| v.focused) == Some(true),
        })
    }

    pub(super) fn focus_window(&mut self, pane: Pane) -> bool {
        if let Some(w) = self.floating.iter_mut().find(|w| w.pane == pane) {
            w.focus = true;
            true
        } else {
            false
        }
    }

    pub(super) fn minimize(&mut self, pane: Pane) {
        self.restore_zoom();
        self.view.customized = true;
        if !self.view.minimized.contains(&pane) {
            self.view.minimized.push(pane);
        }
        self.focus = Pane::Chat;
        self.drawer = None;
    }

    pub(super) fn zoom(&mut self, pane: Pane) {
        self.view.customized = true;
        self.view.zoom = (self.view.zoom != Some(pane)).then_some(pane);
        self.focus = pane;
    }

    fn detach(&mut self, pane: Pane, epoch: u64) {
        if !pane.tool() || self.focus_window(pane) {
            return;
        }
        self.cancel_drag();
        self.restore_zoom();
        self.view.customized = true;
        self.view.minimized.retain(|p| *p != pane);
        self.visible.retain(|(p, _)| *p != pane);
        self.drawer = None;
        self.focus = Pane::Chat;
        self.floating.push(PanelWindow::new(pane, epoch));
    }

    fn remove_window(&mut self, pane: Pane, reveal: bool) {
        self.floating.retain(|w| w.pane != pane);
        if reveal {
            self.reveal(pane);
        }
    }
}

impl Desktop {
    pub(super) fn can_detach(&self, ctx: &Context, pane: Pane) -> bool {
        !ctx.embed_viewports()
            && !self.pinned
            && pane.tool()
            && !self.dock.detached(pane)
            && self.dock.owner == self.deck.active
            && !self.deck.active.is_empty()
            && self.deck.epoch > 0
            && self.deck.switching.is_none()
            && !self.windows.contains(&self.deck.active)
            && (pane != Pane::Browser
                || (cfg!(target_os = "macos") && !self.dock.view.parked && !self.browser_waiting()))
    }

    pub(super) fn detach_panel(&mut self, ctx: &Context, pane: Pane) {
        if self.can_detach(ctx, pane) && self.dock.visible(pane) {
            self.dock.detach(pane, self.deck.epoch);
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    pub(in crate::ui) fn return_panel(&mut self, pane: Pane, reveal: bool) {
        if !self.dock.detached(pane) {
            return;
        }
        #[cfg(target_os = "macos")]
        if pane == Pane::Browser {
            self.browser.redock();
        }
        self.dock.remove_window(pane, reveal);
        if reveal {
            self.list_only = false;
        }
    }

    pub(super) fn return_all_panels(&mut self) {
        while let Some(w) = self.dock.floating.last() {
            self.return_panel(w.pane, false);
        }
    }

    pub(super) fn reconcile_panel_windows(&mut self) {
        if self.dock.floating.is_empty() {
            return;
        }
        if self.dock.owner != self.deck.active
            || self.windows.contains(&self.deck.active)
            || self
                .dock
                .floating
                .iter()
                .any(|w| w.epoch != self.deck.epoch)
            || self.pinned
        {
            self.return_all_panels();
            return;
        }
        let open = self.open_panes();
        for pane in [Pane::Files, Pane::Changes, Pane::Terminal, Pane::Browser] {
            if !open.contains(&pane)
                || (pane == Pane::Browser && (self.dock.view.parked || self.browser_waiting()))
            {
                self.return_panel(pane, false);
            }
        }
    }

    pub(in crate::ui) fn show_panel_windows(
        &mut self,
        ctx: &Context,
        _frame: &eframe::Frame,
        blocked: bool,
    ) {
        if self.dock.floating.is_empty() {
            return;
        }
        self.reconcile_panel_windows();
        for pane in [Pane::Files, Pane::Changes, Pane::Terminal, Pane::Browser] {
            let Some(index) = self.dock.floating.iter().position(|w| w.pane == pane) else {
                continue;
            };
            let w = &mut self.dock.floating[index];
            let id = w.id;
            let listed = ctx.input(|i| i.raw.viewports.contains_key(&id));
            if ctx.embed_viewports() || (w.listed && !listed) {
                self.return_panel(pane, true);
                ctx.request_repaint();
                continue;
            }
            w.listed |= listed;
            let builder = if blocked {
                w.builder().with_window_level(WindowLevel::Normal)
            } else {
                w.builder()
            };
            let mut quit = false;
            let mut dock = false;
            ctx.show_viewport_immediate(id, builder, |ui, class| {
                if class != ViewportClass::Immediate {
                    dock = true;
                    return;
                }
                let child = ui.ctx().clone();
                if child.input(|i| i.viewport().close_requested()) {
                    child.send_viewport_cmd(ViewportCommand::CancelClose);
                    dock = true;
                }
                if child.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::Q)) {
                    quit = true;
                }
                if !Popup::is_any_open(&child)
                    && child.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::W))
                {
                    dock = true;
                }
                if dock || quit {
                    return;
                }
                let w = &mut self.dock.floating[index];
                if std::mem::take(&mut w.focus) {
                    child.send_viewport_cmd(ViewportCommand::Minimized(false));
                    child.send_viewport_cmd(ViewportCommand::Focus);
                }
                let mut area = ui.max_rect();
                ui.painter().rect_filled(area, 0., INK);
                if w.header(ui, self.deck.title(), &mut self.manager) {
                    dock = true;
                    return;
                }
                area.min.y += 34.;
                if blocked {
                    ui.disable();
                }
                if pane == Pane::Browser {
                    #[cfg(target_os = "macos")]
                    {
                        let Some(parent) = w.browser_parent() else {
                            self.deck.notice = "Couldn’t open a separate Browser window.".into();
                            dock = true;
                            return;
                        };
                        let covered = blocked || self.hide_for_image();
                        self.browser
                            .set_expanded(child.input(|i| i.viewport().maximized.unwrap_or(false)));
                        self.browser.capture_available = !covered && self.capture_available();
                        if !self.browser.detached_panel(
                            ui,
                            _frame,
                            area,
                            &self.deck.active,
                            covered,
                            &parent,
                        ) {
                            dock = true;
                            return;
                        }
                        self.browser_actions(&child, covered, true);
                    }
                    return;
                }
                if !self.panel_tabs(ui, pane, &mut area, true) {
                    return;
                }
                let mut body = sub(ui, area, ("window panel", pane));
                match pane {
                    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                    Pane::Files | Pane::Changes => {
                        self.files_panel(&mut body, area, pane == Pane::Changes);
                        if !blocked && self.deck.library.edit.is_some() {
                            child.send_viewport_cmd_to(
                                ViewportId::ROOT,
                                ViewportCommand::Minimized(false),
                            );
                            child.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
                        }
                    }
                    Pane::Terminal => {
                        if !blocked {
                            self.terminal_keyboard(&child);
                        }
                        self.console_panel(&mut body, area);
                    }
                    _ => {}
                }
            });
            if dock {
                self.return_panel(pane, true);
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                ctx.request_repaint();
            }
            if quit {
                self.request_exit(ctx);
                return;
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::ui) fn browser_actions(&mut self, ctx: &Context, covered: bool, window: bool) {
        let detach = self.browser.take_detach_request();
        let minimize = self.browser.take_minimize_request();
        let expand = self.browser.take_expand_request();
        let capture = self.browser.take_capture_request();
        if covered {
            return;
        }
        self.browser.apply_diagnostics(&mut self.deck);
        if capture {
            self.start_tab_capture(ctx);
            if window {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
            }
        } else if detach && !window {
            self.detach_panel(ctx, Pane::Browser);
        } else if minimize && !window {
            self.dock.minimize(Pane::Browser);
        } else if expand {
            if window {
                let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
            } else {
                self.dock.zoom(Pane::Browser);
            }
        } else {
            return;
        }
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    #[cfg(target_os = "macos")]
    pub(in crate::ui) fn browser_expanded(&self) -> bool {
        self.dock.view.zoom == Some(Pane::Browser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Pane::*;

    #[test]
    fn detached_panels_keep_their_slots_and_never_replace_the_chat() {
        let mut dock = Dock::default();
        let open = [Chat, Files, Changes, Terminal, Browser];
        dock.bind("first", &[Chat], |_| false);
        let original = dock.shown(&open, false);
        let divider = (Chat, Files, true);
        dock.view.sizes.insert(divider, 0.53);
        dock.detach(Chat, 1);
        for pane in [Files, Changes, Terminal, Browser] {
            dock.reveal(pane);
            dock.zoom(pane);
            dock.detach(pane, 1);
            dock.detach(pane, 1);
            assert!(dock.visible(pane));
            assert_eq!(dock.view.zoom, None);
            assert_eq!(dock.dismissible(), None);
        }
        assert_eq!(dock.floating.len(), 4);
        assert_eq!(dock.shown(&open, false).items().collect::<Vec<_>>(), [Chat]);
        assert_eq!(dock.tiles, original);
        dock.view.hidden = true;
        dock.reveal(Terminal);
        assert!(dock.view.hidden && dock.detached(Terminal));
        for pane in [Terminal, Changes, Files, Browser] {
            dock.remove_window(pane, true);
        }
        assert_eq!(dock.shown(&open, false), original);
        assert_eq!(dock.view.sizes[&divider], 0.53);
        assert_eq!(dock.focus, Browser);
        assert!(dock.floating.is_empty());
    }

    #[test]
    fn compact_panels_return_as_drawers_and_never_migrate_to_another_chat() {
        let mut dock = Dock::default();
        let open = [Chat, Files, Browser];
        dock.set_viewport(740.);
        dock.bind("first", &[Chat], |_| false);
        dock.shown(&open, false);
        dock.reveal(Files);
        dock.detach(Files, 1);
        assert!(dock.drawer.is_none());
        dock.remove_window(Files, true);
        assert_eq!(dock.drawer, Some(Files));
        dock.minimize(Files);
        dock.minimize(Files);
        assert_eq!(dock.view.minimized, [Files]);
        dock.reveal(Files);
        dock.detach(Browser, 1);
        assert_eq!(dock.bind("second", &open, |_| false), [Chat]);
        assert!(!dock.visible(Browser));
        assert_eq!(dock.bind("first", &[Chat], |_| false), open);
        assert!(dock.floating.is_empty());
    }

    #[test]
    fn title_clicks_pin_only_their_own_window_and_dock_without_dragging() {
        let ctx = Context::default();
        desktop_style(&ctx);
        let mut manager = sidebar::Manager::default();
        for pane in [Files, Changes, Terminal, Browser] {
            let mut window = PanelWindow::new(pane, 1);
            let other = PanelWindow::new(pane, 1);
            assert_ne!(window.id, other.id);
            for (click, dock, level) in [
                (None, false, WindowLevel::Normal),
                (Some(352.), false, WindowLevel::AlwaysOnTop),
                (Some(352.), false, WindowLevel::Normal),
                (Some(308.), true, WindowLevel::Normal),
            ] {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(370., 320.))),
                    ..Default::default()
                };
                if let Some(x) = click {
                    let pos = pos2(x, 16.);
                    input.events.push(Event::PointerMoved(pos));
                    for pressed in [true, false] {
                        input.events.push(Event::PointerButton {
                            pos,
                            pressed,
                            button: PointerButton::Primary,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
                let mut result = false;
                let mut out = ctx.run_ui(input, |ui| {
                    result = window.header(
                        ui,
                        "A very long conversation title that must end before the controls",
                        &mut manager,
                    );
                });
                out.textures_delta.clear();
                assert_eq!(result, dock);
                assert_eq!(window.level(), level);
                assert_eq!(other.level(), WindowLevel::Normal);
                assert!(
                    !out.viewport_output[&ViewportId::ROOT]
                        .commands
                        .contains(&ViewportCommand::StartDrag)
                );
            }
        }
    }
}
