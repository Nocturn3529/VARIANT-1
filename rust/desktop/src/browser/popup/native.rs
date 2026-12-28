use super::{Gate, allowed};
use block2::DynBlock;
use eframe::egui::Context;
use objc2::{
    DeclaredClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, ProtocolObject},
    sel,
};
use objc2_foundation::{NSArray, NSObjectProtocol, NSURL};
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKOpenPanelParameters,
    WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView, WKWebViewConfiguration,
    WKWindowFeatures,
};
use std::{
    cell::{Cell, RefCell},
    ptr,
    rc::Rc,
    time::Instant,
};

fn address(url: Option<Retained<NSURL>>) -> String {
    url.and_then(|value| value.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn normal_navigation(action: &WKNavigationAction) -> bool {
    action.respondsToSelector(sel!(shouldPerformDownload))
        && !unsafe { action.shouldPerformDownload() }
}

// The same delegate serves the opener, child and every frame. WebKit
// expects exactly one decision even for a combined camera and mic request.
fn deny_media(_kind: WKMediaCaptureType, handler: &DynBlock<dyn Fn(WKPermissionDecision)>) {
    handler.call((WKPermissionDecision::Deny,));
}

struct Child {
    view: Retained<WKWebView>,
    document: u64,
}

pub(super) struct State {
    prior: Retained<ProtocolObject<dyn WKUIDelegate>>,
    parent: *const WKWebView,
    document: Rc<Cell<u64>>,
    gate: Rc<Gate>,
    context: Context,
    child: RefCell<Option<Child>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "Variant1BrowserPopupDelegate"]
    #[ivars = State]
    pub(super) struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKUIDelegate for Delegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(
            &self,
            view: &WKWebView,
            config: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            self.open(view, config, action)
        }

        #[unsafe(method(webViewDidClose:))]
        fn closed(&self, view: &WKWebView) {
            if self.matches(view) {
                self.close();
            }
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn upload(
            &self,
            view: &WKWebView,
            options: &WKOpenPanelParameters,
            frame: &WKFrameInfo,
            handler: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let state = self.ivars();
            if ptr::eq(view, state.parent) && !self.active() {
                unsafe {
                    state
                        .prior
                        .webView_runOpenPanelWithParameters_initiatedByFrame_completionHandler(
                            view, options, frame, handler,
                        )
                }
            } else {
                handler.call((ptr::null_mut(),));
            }
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn media(
            &self,
            _view: &WKWebView,
            _origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            kind: WKMediaCaptureType,
            handler: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            deny_media(kind, handler);
        }
    }

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn policy(
            &self,
            view: &WKWebView,
            action: &WKNavigationAction,
            handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let ok = self.matches(view)
                && normal_navigation(action)
                && allowed(&address(unsafe { action.request() }.URL()));
            handler.call((if ok {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn response(
            &self,
            view: &WKWebView,
            response: &WKNavigationResponse,
            handler: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let ok = self.matches(view)
                && unsafe { response.canShowMIMEType() }
                && allowed(&address(unsafe { response.response() }.URL()));
            handler.call((if ok {
                WKNavigationResponsePolicy::Allow
            } else {
                WKNavigationResponsePolicy::Cancel
            },));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn terminate(&self, view: &WKWebView) {
            if self.matches(view) {
                self.close();
            }
        }
    }
);

impl Delegate {
    fn open(
        &self,
        view: &WKWebView,
        config: &WKWebViewConfiguration,
        action: &WKNavigationAction,
    ) -> Option<Retained<WKWebView>> {
        let state = self.ivars();
        if !ptr::eq(view, state.parent) || self.active() {
            return None;
        }
        let page = address(unsafe { view.URL() });
        let target = address(unsafe { action.request() }.URL());
        let foreground = !view.isHiddenOrHasHiddenAncestor()
            && view.window().is_some_and(|window| window.isKeyWindow());
        let eligible = foreground
            && normal_navigation(action)
            && unsafe {
                !view.isLoading()
                    && action
                        .sourceFrame()
                        .is_some_and(|frame| frame.isMainFrame())
                    && action.targetFrame().is_none()
                    && !view
                        .configuration()
                        .preferences()
                        .javaScriptCanOpenWindowsAutomatically()
                    && ptr::eq(
                        &*view.configuration().websiteDataStore(),
                        &*config.websiteDataStore(),
                    )
            };
        let document = state.document.get();
        if !state
            .gate
            .take(&page, document, Instant::now(), &target, eligible)
        {
            return None;
        }
        let container = unsafe { view.superview()? };
        let child = unsafe {
            WKWebView::initWithFrame_configuration(
                WKWebView::alloc(self.mtm()),
                view.frame(),
                config,
            )
        };
        state.child.replace(Some(Child {
            view: child.clone(),
            document,
        }));
        unsafe {
            child.setUIDelegate(Some(ProtocolObject::from_ref(self)));
            child.setNavigationDelegate(Some(ProtocolObject::from_ref(self)));
            container.addSubview(&child);
        }
        state.context.request_repaint();
        Some(child)
    }
    pub(super) fn install(
        view: &WKWebView,
        gate: Rc<Gate>,
        document: Rc<Cell<u64>>,
        context: Context,
        main: MainThreadMarker,
    ) -> Option<Retained<Self>> {
        let prior = unsafe { view.UIDelegate()? };
        if !prior.respondsToSelector(
            sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
        ) {
            return None;
        }
        let delegate = Self::alloc(main).set_ivars(State {
            prior,
            gate,
            document,
            parent: ptr::from_ref(view),
            context,
            child: RefCell::default(),
        });
        let delegate: Retained<Self> = unsafe { msg_send![super(delegate), init] };
        unsafe { view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Some(delegate)
    }

    fn matches(&self, view: &WKWebView) -> bool {
        self.ivars()
            .child
            .borrow()
            .as_ref()
            .is_some_and(|c| ptr::eq(&*c.view, view))
    }

    pub(super) fn active(&self) -> bool {
        self.ivars().child.borrow().is_some()
    }

    pub(super) fn origin(&self) -> Option<String> {
        let view = self.ivars().child.borrow().as_ref()?.view.clone();
        let url = url::Url::parse(&address(unsafe { view.URL() })).ok()?;
        url.has_host().then(|| url.origin().ascii_serialization())
    }

    pub(super) fn layout(&self, parent: &WKWebView) {
        let state = self.ivars();
        let current = state
            .child
            .borrow()
            .as_ref()
            .map(|c| (c.document, c.view.clone()));
        if let Some((document, child)) = current {
            if document != state.document.get() || parent.isHiddenOrHasHiddenAncestor() {
                self.close();
            } else if child.frame() != parent.frame() {
                child.setFrame(parent.frame());
            }
        }
    }

    pub(super) fn close(&self) {
        let state = self.ivars();
        let child = state.child.take();
        if let Some(child) = child {
            unsafe {
                child.view.setUIDelegate(None);
                child.view.setNavigationDelegate(None);
                child.view.stopLoading();
                child.view.removeFromSuperview();
            }
            state.context.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_webkit_capture_request_gets_one_denial() {
        for kind in [
            WKMediaCaptureType::Camera,
            WKMediaCaptureType::Microphone,
            WKMediaCaptureType::CameraAndMicrophone,
            WKMediaCaptureType(99),
        ] {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let log = calls.clone();
            let block = block2::RcBlock::new(move |answer: WKPermissionDecision| {
                log.borrow_mut().push(answer);
            });
            deny_media(kind, &block);
            assert_eq!(calls.borrow().as_slice(), [WKPermissionDecision::Deny]);
        }
    }
}
