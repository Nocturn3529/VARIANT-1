use super::*;
use objc2_app_kit::NSView;
use wry::WebViewExtMacOS;

impl Tab {
    pub(super) fn local_tab(&self) -> bool {
        (self.visible || self.view.is_none()) && self.meta.presented && self.detachable()
    }

    pub(super) fn local_document(&self) -> bool {
        self.local_tab()
            && self.visible
            && self.valid_host()
            && self.document.get() != 0
            && self.address == self.loaded
            && permitted(&self.loaded)
            && self.committed_url().as_ref() == Some(&self.loaded)
            && self.view.as_ref().is_some_and(|view| {
                let native = view.webview();
                !native.isHiddenOrHasHiddenAncestor()
                    && native.window().is_some_and(|w| {
                        w.isVisible() && !w.isMiniaturized() && w.attachedSheet().is_none()
                    })
            })
    }

    pub(super) fn local_origin(&self) -> String {
        if self.loading.get() {
            return "Loading…".into();
        }
        Url::parse(&self.loaded)
            .ok()
            .filter(|url| permitted(url.as_str()))
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_else(|| "Browser".into())
    }

    pub(super) fn detachable(&self) -> bool {
        !self.meta.agent
            && !self.meta.internal
            && !self.popup.active()
            && !self.downloads.controls_active()
            && !self.downloads.reviewing_link()
            && !self.downloads.converted()
    }

    pub(super) fn valid_host(&self) -> bool {
        self.mount.as_ref().is_none_or(window::Mount::visible)
    }

    fn reset_local_access(&mut self) {
        self.popup.close();
        self.downloads.invalidate();
        self.diagnostics = Default::default();
        self.outline = None;
        self.viewport.dismiss();
        self.bounds = None;
    }

    pub(super) fn dock(&mut self) {
        if self.mount.is_some() {
            self.reset_local_access();
            self.mount = None;
            self.visible = false;
        }
    }

    pub(super) fn present_in(&mut self, parent: Option<&NSView>) -> bool {
        let Some(parent) = parent else {
            self.dock();
            return true;
        };
        if self.mount.as_ref().is_some_and(|m| m.matches(parent)) {
            return true;
        }
        if !self.detachable() {
            return false;
        }
        self.dock();
        if self.view.is_none() {
            return true;
        }
        self.reset_local_access();
        if let Some(mount) = self
            .view
            .as_ref()
            .and_then(|v| window::Mount::attach(v, parent))
        {
            self.mount = Some(mount);
            self.visible = false;
            true
        } else {
            false
        }
    }

    pub(super) fn dismiss_tools(&mut self) -> bool {
        self.diagnostics.dismiss()
    }

    pub(super) fn retire_tools(&mut self) {
        self.outline = None;
        if self.diagnostics.open {
            self.diagnostics = Default::default();
        }
    }

    pub(super) fn local_tools(
        &mut self,
        ui: &mut Ui,
        request: &chrome::Request,
        eligible: bool,
        room: bool,
    ) {
        if !eligible || !self.local_tab() || !room || !ui.is_enabled() {
            self.retire_tools();
            return;
        }
        if request.outline {
            self.popup.cancel();
            self.downloads.invalidate();
            self.find = None;
            self.viewport.dismiss();
            self.diagnostics = Default::default();
            self.toggle_outline(ui.ctx());
            ui.ctx().request_repaint();
        } else if request.console || request.inspect {
            self.outline = None;
            self.popup.cancel();
            self.downloads.invalidate();
            self.find = None;
            self.viewport.dismiss();
            self.toggle_diagnostics(request.inspect);
            ui.ctx().request_repaint();
        }
    }
}

impl Browser {
    pub(crate) fn redock(&mut self) {
        for group in self.groups.values_mut() {
            for tab in &mut group.tabs {
                tab.dock()
            }
        }
    }

    pub(crate) fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded
    }

    pub(crate) fn take_detach_request(&mut self) -> bool {
        std::mem::take(&mut self.detach_request)
    }

    pub(crate) fn take_minimize_request(&mut self) -> bool {
        std::mem::take(&mut self.minimize_request)
    }

    pub(crate) fn take_expand_request(&mut self) -> bool {
        std::mem::take(&mut self.expand_request)
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn is_detached_view(&self, owner: &str) -> bool {
        self.groups
            .get(owner)
            .and_then(|g| g.tabs.get(g.current))
            .is_some_and(|t| {
                t.visible
                    && t.meta.presented
                    && t.mount.as_ref().is_some_and(window::Mount::visible)
            })
    }

    pub(crate) fn detached_panel(
        &mut self,
        ui: &mut Ui,
        frame: &eframe::Frame,
        area: Rect,
        owner: &str,
        covered: bool,
        parent: &NSView,
    ) -> bool {
        self.draw_panel(ui, frame, area, owner, covered, Some(parent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blank_user_tabs_can_move_and_show_local_status_without_becoming_documents() {
        let mut tab = Tab::default();
        assert!(tab.detachable());
        assert!(!tab.local_tab());
        tab.meta.presented = true;
        assert!(tab.local_tab() && !tab.local_document());
        tab.meta.agent = true;
        assert!(!tab.detachable() && !tab.local_tab());
        tab.meta.agent = false;
        tab.meta.internal = true;
        assert!(!tab.detachable() && !tab.local_tab());
        tab.meta.internal = false;
        tab.loaded = "https://example.invalid/p?a=secret#private".into();
        tab.address.clone_from(&tab.loaded);
        tab.document.set(1);
        assert_eq!(tab.local_origin(), "https://example.invalid");
        assert!(tab.detachable() && !tab.local_document());
        tab.diagnostics.open = true;
        tab.show(None);
        assert!(!tab.diagnostics.open);
    }
}
