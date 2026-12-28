use objc2::{MainThreadOnly, Message, rc::Retained};
use objc2_app_kit::{NSApplication, NSAutoresizingMaskOptions as Resize, NSView, NSWindow};
use std::ptr;
use wry::{WebView, WebViewExtMacOS, WryWebView};

fn blocked(window: &NSWindow) -> bool {
    window.attachedSheet().is_some()
        || window.sheetParent().is_some()
        || NSApplication::sharedApplication(window.mtm())
            .modalWindow()
            .is_some()
}

fn child(view: &NSView, parent: &NSView) -> bool {
    unsafe { view.superview() }.is_some_and(|p| ptr::eq(&*p, parent))
        && view
            .window()
            .zip(parent.window())
            .is_some_and(|(a, b)| ptr::eq(&*a, &*b))
}

fn relinquish(web: &WryWebView, parent: &NSView) -> bool {
    let Some(window) = web.window() else {
        return true;
    };
    !window.firstResponder().is_some_and(|r| {
        r.downcast_ref::<NSView>()
            .is_some_and(|v| v.isDescendantOf(web))
    }) || window.makeFirstResponder(Some(parent))
}

pub(super) fn focus_controls(view: &WebView) {
    let web = view.webview();
    if let Some(parent) = unsafe { web.superview() } {
        relinquish(&web, &parent);
    }
}

pub(super) struct Mount {
    home: Retained<NSView>,
    host: Retained<NSView>,
    web: Retained<WryWebView>,
    sizing: Resize,
}

impl Mount {
    pub(super) fn attach(view: &WebView, parent: &NSView) -> Option<Self> {
        let web = view.webview();
        let home = unsafe { web.superview()? };
        let from = home.window()?;
        let to = parent.window()?;
        if ptr::eq(&*from, &*to)
            || blocked(&from)
            || blocked(&to)
            || !child(&web, &home)
            || !relinquish(&web, &home)
        {
            return None;
        }
        let mount = Self {
            home,
            host: parent.retain(),
            sizing: web.autoresizingMask(),
            web,
        };
        mount.web.setHidden(true);
        mount.web.removeFromSuperview();
        mount.web.setAutoresizingMask(Resize::ViewNotSizable);
        mount.host.addSubview(&mount.web);
        mount.matches(parent).then_some(mount)
    }

    pub(super) fn matches(&self, parent: &NSView) -> bool {
        ptr::eq(&*self.host, parent) && child(&self.web, parent)
    }

    pub(super) fn visible(&self) -> bool {
        self.matches(&self.host)
            && !self.web.isHiddenOrHasHiddenAncestor()
            && self
                .host
                .window()
                .is_some_and(|w| w.isVisible() && !w.isMiniaturized() && !blocked(&w))
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if unsafe { self.web.superview() }.is_none_or(|p| ptr::eq(&*p, &*self.host)) {
            relinquish(&self.web, &self.host);
            self.web.setHidden(true);
            self.web.removeFromSuperview();
            self.web.setAutoresizingMask(self.sizing);
            self.home.addSubview(&self.web);
        }
    }
}
