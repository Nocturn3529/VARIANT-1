use super::{Tab, document, failure};
use objc2::rc::Retained;
use objc2_web_kit::WKBackForwardListItem;
use serde_json::Value;
use wry::WebViewExtMacOS;

pub(super) enum Movement {
    Visit(Retained<WKBackForwardListItem>),
    Reload,
}

fn unavailable() -> Value {
    failure(
        "NAVIGATION_UNCONFIRMED",
        "Inspect this tab before navigating again.",
    )
}

impl Movement {
    pub(super) fn start(tab: &Tab, action: &str) -> Result<Option<Self>, Value> {
        let view = tab.view.as_ref().ok_or_else(document::stale)?;
        if view.url().as_deref().ok() != Some(tab.address_for_host()) {
            return Err(document::stale());
        }
        let view = view.webview();
        unsafe {
            if view.isLoading() {
                return Err(document::stale());
            }
            if action == "reload" {
                let load = view.reload().ok_or_else(unavailable)?;
                tab.tracker.borrow_mut().issue(load);
                return Ok(Some(Self::Reload));
            }
            let list = view.backForwardList();
            let (Some(item), back) = (match action {
                "back" => (list.backItem(), true),
                "forward" => (list.forwardItem(), false),
                _ => return Err(document::stale()),
            }) else {
                return Ok(None);
            };
            let load = if back {
                view.goBack()
            } else {
                view.goForward()
            }
            .ok_or_else(unavailable)?;
            tab.tracker.borrow_mut().issue(load);
            Ok(Some(Self::Visit(item)))
        }
    }

    pub(super) fn ready(&self, tab: &Tab, prior: u64) -> Result<bool, Value> {
        let view = tab.view.as_ref().ok_or_else(unavailable)?.webview();
        unsafe {
            if tab.loading.get() || view.isLoading() {
                return Ok(false);
            }
            match self {
                Self::Reload => Ok(tab.document.get() != prior),
                Self::Visit(item) => {
                    let current = view.backForwardList().currentItem();
                    if !current.is_some_and(|v| std::ptr::eq(&*v, &**item)) {
                        if tab.document.get() != prior {
                            return Err(unavailable());
                        }
                        return Ok(false);
                    }
                    if tab.document.get() == prior {
                        tab.tracker.borrow_mut().same_document();
                        tab.document.set(super::super::next_document());
                    }
                    Ok(true)
                }
            }
        }
    }
}
