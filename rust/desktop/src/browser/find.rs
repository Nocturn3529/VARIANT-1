use super::*;
use block2::RcBlock;
use objc2_foundation::NSString;
use objc2_web_kit::{WKFindConfiguration, WKFindResult};
use std::ptr::NonNull;
use wry::WebViewExtMacOS;

pub(super) struct Find {
    epoch: u64,
    query: String,
    found: Rc<Cell<Option<bool>>>,
    focus: bool,
}

impl Find {
    fn new(epoch: u64) -> Self {
        Self {
            epoch,
            query: String::new(),
            found: Rc::default(),
            focus: true,
        }
    }

    fn run(&mut self, view: &WebView, ctx: &Context, backwards: bool) {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        self.found = Rc::default();
        let weak = Rc::downgrade(&self.found);
        let repaint = ctx.clone();
        let complete = RcBlock::new(move |result: NonNull<WKFindResult>| {
            if let Some(found) = weak.upgrade() {
                found.set(Some(unsafe { result.as_ref().matchFound() }));
                repaint.request_repaint();
            }
        });
        unsafe {
            let config = WKFindConfiguration::new(main);
            config.setBackwards(backwards);
            config.setWraps(true);
            view.webview()
                .findString_withConfiguration_completionHandler(
                    &NSString::from_str(&self.query),
                    Some(&config),
                    &complete,
                );
        }
    }

    fn row(&mut self, ui: &mut Ui, rect: Rect, view: Option<&WebView>) -> bool {
        ui.painter()
            .rect_filled(rect, 0., Color32::from_rgb(14, 15, 15));
        let end = |i: f32| {
            Rect::from_center_size(
                pos2(rect.right() - 18. - i * 27., rect.center().y),
                Vec2::splat(24.),
            )
        };
        let missing = !self.query.is_empty() && (view.is_none() || self.found.get() == Some(false));
        let width = if missing { 60. } else { 0. };
        let text = Rect::from_min_max(
            pos2(rect.left() + 6., end(0.).top()),
            pos2(end(2.).left() - 4. - width, end(0.).bottom()),
        );
        let id = ui.make_persistent_id("query");
        let focused = ui.memory(|m| m.has_focus(id));
        let hit = chrome::input(
            ui,
            text,
            id,
            &mut self.query,
            "Find in page",
            std::mem::take(&mut self.focus),
            512,
        );
        if missing {
            ui.painter().text(
                text.right_center() + vec2(5., 0.),
                Align2::LEFT_CENTER,
                "No match",
                FontId::proportional(11.),
                MUTED,
            );
        }
        if hit.gained_focus()
            && let Some(view) = view
        {
            window::focus_controls(view);
        }
        let enabled = view.is_some() && !self.query.is_empty();
        let prev = chrome::button(ui, end(2.), "Previous match", Icon::Back, enabled, false);
        let next = chrome::button(ui, end(1.), "Next match", Icon::Forward, enabled, false);
        let close = chrome::button(ui, end(0.), "Close find", Icon::Close, true, false);
        let escape = focused && ui.input(|i| i.key_pressed(Key::Escape));
        if escape || close {
            self.query.clear();
            if let Some(view) = view {
                self.run(view, ui.ctx(), false);
            }
            return false;
        }
        let enter = enabled && focused && ui.input(|i| i.key_pressed(Key::Enter));
        if (hit.changed() || prev || next || enter)
            && let Some(view) = view
        {
            self.run(
                view,
                ui.ctx(),
                prev || enter && ui.input(|i| i.modifiers.shift),
            );
            if enter {
                hit.request_focus();
            }
        }
        true
    }
}

impl Tab {
    pub(super) fn toggle_find(&mut self, ctx: &Context) {
        if let Some(mut find) = self.find.take() {
            if let Some(view) = &self.view
                && find.epoch == self.document.get()
            {
                find.query.clear();
                find.run(view, ctx, false);
            }
        } else {
            self.find = Some(Find::new(self.document.get()));
        }
        ctx.request_repaint();
    }

    pub(super) fn search(&mut self, ui: &mut Ui, area: Rect, ready: bool) -> f32 {
        let Some(find) = self.find.as_mut() else {
            return 0.;
        };
        if !ready || find.epoch != self.document.get() || self.address != self.loaded {
            self.find = None;
            return 0.;
        }
        let row = Rect::from_min_size(area.min, vec2(area.width(), chrome::SEARCH));
        let mut bar = sub(ui, row, ("browser-find", &self.meta.id));
        if !find.row(&mut bar, row, self.view.as_ref()) {
            self.find = None;
            ui.ctx().request_repaint();
        }
        chrome::SEARCH
    }
}
