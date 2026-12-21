use super::{
    Command, Download, Tab, address,
    transfer::{Inbox, Transfer},
};
use eframe::{Frame, egui};
use std::{
    cell::Cell,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use tempfile::TempDir;
use webview2_com::{
    HistoryChangedEventHandler, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::*, NewWindowRequestedEventHandler, ProcessFailedEventHandler,
    SourceChangedEventHandler, take_pwstr,
};
use windows::core::{BOOL, Interface, PWSTR};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};
use wry::{
    PageLoadEvent, PermissionResponse, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NAVIGATION: &str = "Couldn’t open that page. Check the address or try another tab.";

pub(super) struct Session {
    environment: ICoreWebView2Environment,
    profile: PrivateProfile,
}

// WebView2 can still hold files after the final controller closes. Wait for
// this profile's browser process, never a future process with the same PID.
pub(super) struct PrivateProfile {
    directory: TempDir,
    browser: OwnedHandle,
    ctx: egui::Context,
}

impl Session {
    pub(super) fn retire(self) -> PrivateProfile {
        drop(self.environment);
        self.profile
    }
}

impl PrivateProfile {
    fn new(directory: TempDir, web: &ICoreWebView2, ctx: &egui::Context) -> Result<Self> {
        let mut pid = 0;
        let browser = unsafe {
            web.BrowserProcessId(&mut pid)?;
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        Ok(Self {
            directory,
            browser,
            ctx: ctx.clone(),
        })
    }

    pub(super) fn exited(&self, wait: Duration) -> bool {
        let exited = unsafe {
            WaitForSingleObject(self.browser.as_raw_handle(), wait.as_millis() as u32)
                == WAIT_OBJECT_0
        };
        if !exited && wait.is_zero() {
            self.ctx.request_repaint_after(Duration::from_millis(100));
        }
        exited
    }
}

struct Events {
    ctx: egui::Context,
    front: Cell<bool>,
    loading: Cell<bool>,
    dirty: Cell<bool>,
    title: Cell<Option<String>>,
    new_tab: Cell<Option<String>>,
    error: Cell<Option<&'static str>>,
    document: Cell<u64>,
    downloads: Inbox,
}

impl Events {
    fn changed(&self) {
        self.dirty.set(true);
        self.ctx.request_repaint();
    }

    fn failed(&self, error: &'static str) {
        self.loading.set(false);
        self.error.set(Some(error));
        self.changed();
    }
}

pub(super) struct Guest {
    events: Rc<Events>,
    transfer: Option<Transfer>,
    view: WebView,
    bounds: Option<egui::Rect>,
}

impl Guest {
    pub(super) fn create(
        frame: &Frame,
        ctx: &egui::Context,
        session: &mut Option<Session>,
        id: u64,
    ) -> Result<Self> {
        let events = Rc::new(Events {
            ctx: ctx.clone(),
            front: Cell::new(false),
            loading: Cell::new(false),
            dirty: Cell::new(false),
            title: Cell::default(),
            new_tab: Cell::default(),
            error: Cell::default(),
            document: Cell::new(0),
            downloads: Inbox::default(),
        });
        let fresh = if session.is_none() {
            Some(tempfile::Builder::new().prefix("v1-web-").tempdir()?)
        } else {
            None
        };
        let location = match (session.as_ref(), &fresh) {
            (Some(s), _) => s.profile.directory.path(),
            (_, Some(dir)) => dir.path(),
            _ => unreachable!(),
        };
        let mut context = WebContext::new(Some(location.to_owned()));
        let nav = events.clone();
        let load = events.clone();
        let page = events.clone();
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_visible(false)
            .with_focused(false)
            .with_incognito(true)
            .with_devtools(false)
            .with_general_autofill_enabled(false)
            .with_browser_extensions_enabled(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_additional_browser_args("--no-first-run")
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_navigation_handler(move |url| {
                if address(&url).is_none() {
                    nav.failed(super::INVALID);
                    return false;
                }
                nav.loading.set(true);
                nav.changed();
                true
            })
            .with_document_title_changed_handler(move |title| {
                page.title.set(Some(
                    title
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(200)
                        .collect(),
                ));
                page.changed();
            })
            .with_on_page_load_handler(move |event, _| {
                if matches!(event, PageLoadEvent::Started) {
                    load.document.set(load.document.get().wrapping_add(1));
                } else {
                    load.loading.set(false);
                }
                load.changed();
            });
        if let Some(group) = session.as_ref() {
            builder = builder.with_environment(group.environment.clone());
        }
        let view = builder.build_as_child(frame)?;
        let environment = view.environment();
        let web = view.webview();
        unsafe {
            let mut actual = PWSTR::null();
            environment
                .cast::<ICoreWebView2Environment7>()?
                .UserDataFolder(&mut actual)?;
            let path = PathBuf::from(take_pwstr(actual));
            let profile = web.cast::<ICoreWebView2_13>()?.Profile()?;
            let mut private = BOOL::default();
            profile.IsInPrivateModeEnabled(&mut private)?;
            if !private.as_bool() || path.canonicalize()? != location.canonicalize()? {
                return Err("The browser did not use the requested private profile".into());
            }
            view.controller()
                .cast::<ICoreWebView2Controller4>()?
                .SetAllowExternalDrop(false)?;
            let settings = web.Settings()?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            settings
                .cast::<ICoreWebView2Settings4>()?
                .SetIsPasswordAutosaveEnabled(false)?;
        }
        listen(&web, &events, id)?;
        if let Some(directory) = fresh {
            *session = Some(Session {
                environment,
                profile: PrivateProfile::new(directory, &web, ctx)?,
            });
        }
        Ok(Self {
            events,
            transfer: None,
            view,
            bounds: None,
        })
    }

    pub(super) fn navigate(&self, url: &str) {
        self.events.loading.set(true);
        if self.view.load_url(url).is_err() {
            self.events.failed(NAVIGATION);
        }
    }

    pub(super) fn control(&self, command: Command) {
        let ok = match command {
            Command::Back(_) => self.view.go_back().is_ok(),
            Command::Forward(_) => self.view.go_forward().is_ok(),
            Command::Reload(_) => self.view.reload().is_ok(),
            Command::Stop(_) => {
                self.events.loading.set(false);
                unsafe { self.view.webview().Stop().is_ok() }
            }
            _ => false,
        };
        if !ok {
            self.events.failed(NAVIGATION)
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.events.front.get()
    }

    pub(super) fn hide(&mut self) {
        if self.events.front.replace(false) {
            let _ = self.view.set_visible(false);
            self.events.new_tab.take();
        }
    }

    pub(super) fn show(&mut self, bounds: egui::Rect) -> bool {
        if self.bounds != Some(bounds) {
            let rect = wry::Rect {
                position: wry::dpi::PhysicalPosition::new(
                    bounds.left() as i32,
                    bounds.top() as i32,
                )
                .into(),
                size: wry::dpi::PhysicalSize::new(bounds.width() as u32, bounds.height() as u32)
                    .into(),
            };
            if self.view.set_bounds(rect).is_err() {
                return false;
            }
            self.bounds = Some(bounds);
        }
        if !self.visible() {
            if self.view.set_visible(true).is_err() {
                return false;
            }
            self.events.front.set(true);
        }
        true
    }

    pub(super) fn new_tab(&self) -> Option<String> {
        self.events.new_tab.take().filter(|_| self.visible())
    }
    pub(super) fn error(&self) -> Option<&'static str> {
        self.events.error.take()
    }

    pub(super) fn poll(&mut self, tab: &mut Tab) {
        let ev = &self.events;
        if ev.dirty.replace(false) {
            if let Some(title) = ev.title.take() {
                tab.title = title;
            }
            if let Ok(url) = self.view.url()
                && address(&url).is_some()
            {
                tab.url = url;
            }
            tab.can_back = self.view.can_go_back().unwrap_or(false);
            tab.can_forward = self.view.can_go_forward().unwrap_or(false);
            tab.can_reload = true;
        }
        tab.loading = ev.loading.get();
        if let Some(offer) = ev.downloads.take() {
            self.transfer = Some(offer);
        }
        if let Some(task) = &mut self.transfer {
            task.poll(ev.document.get());
            if task.active() {
                ev.ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }

    pub(super) fn download(&self) -> Option<Download> {
        self.transfer.as_ref().map(|job| job.status.clone())
    }

    pub(super) fn transfer(&mut self, cmd: Command, profile: &Path, chosen: Option<PathBuf>) {
        let Some(job) = &mut self.transfer else {
            return;
        };
        match cmd {
            Command::Cancel(_) => job.cancel(),
            Command::Save(_) if self.events.front.get() => {
                job.save(&self.view, profile, &self.events.document, chosen);
            }
            Command::Dismiss(_) if !job.active() => self.transfer = None,
            _ => {}
        }
        self.events.ctx.request_repaint();
    }

    #[cfg(feature = "smoke")]
    pub(super) fn loopback(&self) -> bool {
        self.visible()
            && self
                .view
                .url()
                .ok()
                .and_then(|s| address(&s))
                .is_some_and(|u| u.scheme() == "http" && u.host_str() == Some("127.0.0.1"))
    }

    #[cfg(feature = "smoke")]
    pub(super) fn click(&self, selector: &str) -> bool {
        use webview2_com::{
            CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler,
        };
        use windows::core::HSTRING;
        if !self.loopback() || !matches!(selector, "#follow" | "#decline" | "#cancel" | "#complete")
        {
            return false;
        }
        let js = format!(
            "(() => {{const a=document.querySelector('a{selector}'); a.scrollIntoView({{block:'center'}});const r=a.getBoundingClientRect();return [r.left+8,r.top+r.height/2]}})()"
        );
        let web = self.view.webview();
        let target = web.clone();
        let active = Rc::downgrade(&self.events);
        let document = self.events.document.get();
        let callback = ExecuteScriptCompletedHandler::create(Box::new(
            move |result, value: String| {
                result?;
                let Some(ev) = active.upgrade() else {
                    return Ok(());
                };
                if !ev.front.get() || ev.document.get() != document {
                    return Ok(());
                }
                let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&value) else {
                    return Ok(());
                };
                for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
                    let params = serde_json::json!({"type":kind, "button":"left","buttons":buttons,"x":x,"y":y,"clickCount":1});
                    unsafe {
                        target.CallDevToolsProtocolMethod(
                            windows::core::w!("Input.dispatchMouseEvent"),
                            &HSTRING::from(params.to_string()),
                            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                                |result, _| result,
                            )),
                        )?;
                    }
                }
                Ok(())
            },
        ));
        unsafe { web.ExecuteScript(&HSTRING::from(js), &callback).is_ok() }
    }
}

fn listen(web: &ICoreWebView2, events: &Rc<Events>, id: u64) -> windows::core::Result<()> {
    let mut token = 0;
    unsafe {
        let ev = events.clone();
        web.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                ev.changed();
                Ok(())
            })),
            &mut token,
        )?;
        let ev = events.clone();
        web.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, _| {
                ev.changed();
                Ok(())
            })),
            &mut token,
        )?;
        let ev = events.clone();
        web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                ev.failed("This browser process stopped. Close the tab and try again.");
                Ok(())
            })),
            &mut token,
        )?;
        let ev = events.clone();
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                args.SetHandled(true)?;
                let mut user = BOOL::default();
                args.IsUserInitiated(&mut user)?;
                if user.as_bool() && ev.front.get() {
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    if let Some(url) = address(&take_pwstr(uri)) {
                        ev.new_tab.set(Some(url.into()));
                        ev.changed();
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        web.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetCancel(true)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        let ev = Rc::downgrade(events);
        super::transfer::install(web, move |args| {
            if let Some(ev) = ev.upgrade()
                && ev.front.get()
            {
                ev.downloads.offer(args, id, ev.document.get())?;
                ev.changed();
            } else {
                args.SetCancel(true)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}
