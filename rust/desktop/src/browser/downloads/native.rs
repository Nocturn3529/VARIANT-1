use super::{
    Signals,
    output::MAX_BYTES,
    transfer::{Choice, Decision, Request, Transfer},
};
use block2::{DynBlock, RcBlock};
use eframe::egui::Context;
use objc2::{
    DeclaredClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{NSEventModifierFlags, NSModalResponseOK, NSSavePanel};
use objc2_foundation::{
    NSData, NSError, NSObjectProtocol, NSProgressReporting, NSString, NSURL, NSURLResponse,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKNavigationType,
    WKWebView,
};
use std::{cell::Cell, ptr, rc::Rc};

pub(super) struct State {
    prior: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    signals: Rc<Signals>,
    navigation: super::super::navigation::Observer,
    context: Context,
    view: usize,
}

fn address(url: Option<Retained<NSURL>>) -> String {
    url.and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn key(download: &WKDownload) -> usize {
    ptr::from_ref(download) as usize
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "Variant1BrowserSaveDelegate"]
    #[ivars = State]
    pub(super) struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn policy(
            &self,
            view: &WKWebView,
            action: &WKNavigationAction,
            handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            if self.offer_link(view, action) {
                handler.call((WKNavigationActionPolicy::Cancel,));
                self.ivars().context.request_repaint();
                return;
            }
            unsafe {
                self.ivars()
                    .prior
                    .webView_decidePolicyForNavigationAction_decisionHandler(view, action, handler)
            }
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn response(
            &self,
            view: &WKWebView,
            response: &WKNavigationResponse,
            handler: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            unsafe {
                self.ivars()
                    .prior
                    .webView_decidePolicyForNavigationResponse_decisionHandler(
                        view, response, handler,
                    )
            }
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn started(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            let state = self.ivars();
            if state.view == ptr::from_ref(view) as usize
                && let Some(token) = navigation
            {
                super::super::diagnostics::disable(view);
                state.signals.gate.dismiss_link();
                state
                    .navigation
                    .tracker
                    .borrow_mut()
                    .started(token.retain());
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn provisional_failure(
            &self,
            view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.navigation_failed(view, navigation, error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn load_failure(
            &self,
            view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.navigation_failed(view, navigation, error);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn commit(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            let state = self.ivars();
            if state.view != ptr::from_ref(view) as usize || !state.navigation.matches(navigation) {
                return;
            }
            state.signals.invalidate();
            state.signals.converted.set(false);
            unsafe { state.prior.webView_didCommitNavigation(view, navigation) }
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finish(&self, view: &WKWebView, navigation: Option<&WKNavigation>) {
            let state = self.ivars();
            if state.view != ptr::from_ref(view) as usize
                || !state
                    .navigation
                    .tracker
                    .borrow_mut()
                    .settle(navigation, false)
            {
                return;
            }
            unsafe {
                self.ivars()
                    .prior
                    .webView_didFinishNavigation(view, navigation)
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn terminated(&self, view: &WKWebView) {
            let state = self.ivars();
            if state.view != ptr::from_ref(view) as usize {
                return;
            }
            super::super::diagnostics::disable(view);
            state.navigation.invalidate();
            state.context.request_repaint();
            self.ivars().signals.invalidate();
            unsafe {
                self.ivars()
                    .prior
                    .webViewWebContentProcessDidTerminate(view)
            }
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn from_action(
            &self,
            view: &WKWebView,
            action: &WKNavigationAction,
            download: &WKDownload,
        ) {
            let main = unsafe { action.targetFrame().is_some_and(|f| f.isMainFrame()) };
            self.convert(view, download, main);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn from_response(
            &self,
            view: &WKWebView,
            response: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            self.convert(view, download, unsafe { response.isForMainFrame() });
        }
    }

    unsafe impl WKDownloadDelegate for Delegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn destination(
            &self,
            download: &WKDownload,
            response: &NSURLResponse,
            name: &NSString,
            handler: &DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let block = handler.copy();
            let decision = Decision::new(move |path| {
                let url = path.and_then(NSURL::from_file_path);
                block.call((url
                    .as_deref()
                    .map_or(ptr::null_mut(), |u| ptr::from_ref(u).cast_mut()),));
            });
            self.ivars().signals.gate.offer(
                key(download),
                &address(response.URL()),
                &name.to_string(),
                response.expectedContentLength(),
                decision,
            );
            self.ivars().context.request_repaint();
        }

        #[unsafe(method(downloadDidFinish:))]
        fn saved(&self, download: &WKDownload) {
            self.ivars().signals.gate.completed(key(download), true);
            self.ivars().context.request_repaint();
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn failed(&self, download: &WKDownload, _error: &NSError, _resume: Option<&NSData>) {
            self.ivars().signals.gate.completed(key(download), false);
            self.ivars().context.request_repaint();
        }
    }
);

impl Delegate {
    fn offer_link(&self, view: &WKWebView, action: &WKNavigationAction) -> bool {
        let state = self.ivars();
        if state.view != ptr::from_ref(view) as usize
            || state.signals.converted.get()
            || state.navigation.tracker.borrow().failed()
        {
            return false;
        }
        unsafe {
            if action.navigationType() != WKNavigationType::LinkActivated
                || action.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask
                    != NSEventModifierFlags::Command
                || action.buttonNumber() != 0
                || !action.respondsToSelector(sel!(shouldPerformDownload))
                || action.shouldPerformDownload()
                || view.isLoading()
                || view.isHiddenOrHasHiddenAncestor()
            {
                return false;
            }
            let (Some(source), Some(target)) = (action.sourceFrame(), action.targetFrame()) else {
                return false;
            };
            let main = |frame: &objc2_web_kit::WKFrameInfo| {
                frame.isMainFrame() && frame.webView().is_some_and(|v| ptr::eq(&*v, view))
            };
            let request = action.request();
            if !main(&source)
                || !main(&target)
                || !request.HTTPMethod().is_some_and(|s| s.to_string() == "GET")
                || request.HTTPBody().is_some()
                || request.HTTPBodyStream().is_some()
            {
                return false;
            }
            let page = address(view.URL());
            if page != address(source.request().URL()) {
                return false;
            }
            state.signals.gate.offer_link(
                Request {
                    view: state.view,
                    document: state.navigation.document.get(),
                    main_frame: true,
                    front: view.window().is_some_and(|w| {
                        w.isVisible() && w.isKeyWindow() && w.attachedSheet().is_none()
                    }),
                    user: true,
                    page: &page,
                    url: &address(request.URL()),
                },
                std::time::Instant::now(),
            )
        }
    }

    fn navigation_failed(
        &self,
        view: &WKWebView,
        navigation: Option<&WKNavigation>,
        error: &NSError,
    ) {
        let state = self.ivars();
        let reason = match (error.domain().to_string().as_str(), error.code()) {
            ("NSURLErrorDomain", -1001) => "The request timed out.",
            ("NSURLErrorDomain", -1003 | -1006) => "Server not found.",
            ("NSURLErrorDomain", -1004) => "Couldn’t reach the server.",
            ("NSURLErrorDomain", -1005) => "Connection lost.",
            ("NSURLErrorDomain", -1009) => "Network offline.",
            ("NSURLErrorDomain", -1206..=-1200) => "Secure connection failed.",
            _ => "Page failed to load.",
        };
        if state.view == ptr::from_ref(view) as usize && state.navigation.fail(navigation, reason) {
            state.signals.gate.dismiss_link();
            state.context.request_repaint();
        }
    }

    pub fn install(
        view: &WKWebView,
        signals: Rc<Signals>,
        navigation: super::super::navigation::Observer,
        context: Context,
        main: MainThreadMarker,
    ) -> Option<Retained<Self>> {
        let prior = unsafe { view.navigationDelegate()? };
        if !view.respondsToSelector(sel!(startDownloadUsingRequest:completionHandler:))
            || ![
                sel!(webView:decidePolicyForNavigationAction:decisionHandler:),
                sel!(webView:decidePolicyForNavigationResponse:decisionHandler:),
                sel!(webView:didCommitNavigation:),
                sel!(webView:didFinishNavigation:),
                sel!(webViewWebContentProcessDidTerminate:),
            ]
            .iter()
            .all(|&s| prior.respondsToSelector(s))
        {
            return None;
        }
        let delegate = Self::alloc(main).set_ivars(State {
            prior,
            signals,
            navigation,
            context,
            view: ptr::from_ref(view) as usize,
        });
        let delegate: Retained<Self> = unsafe { msg_send![super(delegate), init] };
        unsafe { view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Some(delegate)
    }

    fn convert(&self, view: &WKWebView, download: &WKDownload, main: bool) {
        let data = self.ivars();
        data.signals.gate.dismiss_link();
        data.context.request_repaint();
        if main {
            data.signals.converted.set(true);
        }
        unsafe {
            let frame = download.originatingFrame();
            let owner = |v: Retained<WKWebView>| ptr::eq(&*v, view);
            let origin = address(frame.request().URL());
            let request = address(download.originalRequest().and_then(|r| r.URL()));
            let progress = download.progress();
            let retained = download.retain();
            let transfer = Transfer {
                id: key(download),
                bounded: Box::new(move || {
                    progress.completedUnitCount() <= MAX_BYTES as i64
                        && progress.totalUnitCount() <= MAX_BYTES as i64
                }),
                stop: Box::new(move || retained.cancel(None)),
            };
            let eligible = data.signals.gate.accept(
                Request {
                    view: ptr::from_ref(view) as usize,
                    document: data.navigation.document.get(),
                    main_frame: main
                        && frame.isMainFrame()
                        && frame.webView().is_some_and(owner)
                        && download.webView().is_some_and(owner)
                        && ptr::from_ref(view) as usize == data.view,
                    user: download.isUserInitiated(),
                    front: !view.isHiddenOrHasHiddenAncestor()
                        && view
                            .window()
                            .is_some_and(|window| window.isVisible() && window.isKeyWindow()),
                    page: &origin,
                    url: &request,
                },
                transfer,
            );
            if eligible {
                download.setDelegate(Some(ProtocolObject::from_ref(self)));
            }
        }
    }
}

pub(super) fn choose(name: &str, source: &str, view: &WKWebView, ctx: &Context) -> Option<Choice> {
    let window = view.window().filter(|w| w.isVisible() && w.isKeyWindow())?;
    let picker = NSSavePanel::savePanel(MainThreadMarker::new()?);
    picker.setCanCreateDirectories(false);
    picker.setNameFieldStringValue(&NSString::from_str(name));
    picker.setMessage(Some(&NSString::from_str(&format!(
        "Save a local copy from {source}. Choose a new filename. No file will be shared with the chat."
    ))));
    let value = Rc::new(Cell::new(None));
    let (choice, panel, context) = (value.clone(), picker.clone(), ctx.clone());
    let block = RcBlock::new(move |result| {
        let path = (result == NSModalResponseOK)
            .then(|| panel.URL())
            .flatten()
            .filter(|u| u.isFileURL())
            .and_then(|u| u.to_file_path());
        choice.set(Some(path));
        context.request_repaint();
    });
    picker.beginSheetModalForWindow_completionHandler(&window, &block);
    Some(Choice {
        value,
        dismiss: Some(Box::new(move || unsafe { picker.cancel(None) })),
    })
}
