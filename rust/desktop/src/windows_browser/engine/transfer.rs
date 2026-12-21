use super::{
    Download, Phase, address, next_id,
    output::{self, MAX_BYTES, Output},
};
use std::{
    cell::Cell,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::{DownloadStartingEventHandler, Microsoft::Web::WebView2::Win32::*, take_pwstr};
use windows::core::{HSTRING, Interface, PWSTR, Result};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_NODEREFERENCELINKS, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use wry::{WebView, WebViewExtWindows};

type Args = ICoreWebView2DownloadStartingEventArgs;
type Operation = ICoreWebView2DownloadOperation;

pub(super) fn install(
    web: &ICoreWebView2,
    receive: impl Fn(&Args) -> Result<()> + 'static,
) -> Result<()> {
    let mut token = 0;
    unsafe {
        web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                    receive(&args)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    busy: Rc<Cell<bool>>,
    offer: Cell<Option<Transfer>>,
}

impl Inbox {
    pub(super) fn offer(&self, args: &Args, tab: u64, document: u64) -> Result<()> {
        if self.busy.get() {
            return Ok(());
        }
        let (operation, url, name) = unsafe {
            let operation = args.DownloadOperation()?;
            let mut uri = PWSTR::null();
            operation.Uri(&mut uri)?;
            let Some(url) = address(&take_pwstr(uri)) else {
                return Ok(());
            };
            let mut suggested = PWSTR::null();
            args.ResultFilePath(&mut suggested)?;
            let path = PathBuf::from(take_pwstr(suggested));
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .filter(|n| output::valid_name(n))
                .unwrap_or("download.bin")
                .to_owned();
            (operation, url, name)
        };
        let total = total(&operation);
        if total.is_some_and(|n| n > MAX_BYTES) {
            return Ok(());
        }
        let decision = Decision {
            args: args.clone(),
            hold: Some(unsafe { args.GetDeferral()? }),
        };
        self.busy.set(true);
        self.offer.set(Some(Transfer {
            status: Download {
                id: next_id(),
                tab,
                source: url.origin().ascii_serialization(),
                name,
                received: 0,
                total,
                phase: Phase::Review,
            },
            document,
            start: Instant::now(),
            decision: Some(decision),
            operation,
            output: None,
            busy: self.busy.clone(),
        }));
        Ok(())
    }

    pub(super) fn take(&self) -> Option<Transfer> {
        self.offer.take()
    }
}

fn total(operation: &Operation) -> Option<u64> {
    let mut n = -1;
    unsafe {
        operation.TotalBytesToReceive(&mut n).ok()?;
    }
    u64::try_from(n).ok().filter(|n| *n > 0)
}

// Keep the default cancellation until a live review has chosen a fresh staging path.
struct Decision {
    args: Args,
    hold: Option<ICoreWebView2Deferral>,
}

impl Decision {
    fn approve(mut self, staging: &Path) -> Result<()> {
        unsafe {
            self.args.SetResultFilePath(&HSTRING::from(staging))?;
            self.args.SetCancel(false)?;
            self.hold.take().unwrap().Complete()
        }
    }
}

impl Drop for Decision {
    fn drop(&mut self) {
        if let Some(hold) = self.hold.take() {
            unsafe {
                let _ = self.args.SetCancel(true);
                let _ = hold.Complete();
            }
        }
    }
}

pub(super) struct Transfer {
    pub(super) status: Download,
    document: u64,
    start: Instant,
    decision: Option<Decision>,
    operation: Operation,
    output: Option<Output>,
    busy: Rc<Cell<bool>>,
}

impl Transfer {
    pub(super) fn active(&self) -> bool {
        matches!(
            self.status.phase,
            Phase::Review | Phase::Choosing | Phase::Saving | Phase::Cancelling
        )
    }
    fn end(&mut self, phase: Phase) {
        #[cfg(feature = "smoke")]
        eprintln!(
            "Manual transfer finished {phase:?}, {} bytes",
            self.status.received
        );
        self.status.phase = phase;
        self.decision = None;
        self.output = None;
        self.busy.set(false);
    }

    pub(super) fn save(
        &mut self,
        view: &WebView,
        profile: &Path,
        document: &Cell<u64>,
        chosen: Option<PathBuf>,
    ) {
        if self.status.phase != Phase::Review {
            return;
        }
        if self.document != document.get() || self.start.elapsed() > Duration::from_secs(120) {
            return self.cancel();
        }
        self.status.phase = Phase::Choosing;
        let Some(dest) = chosen.or_else(|| choose(view, &self.status.name)) else {
            return self.cancel();
        };
        if self.document != document.get() {
            return self.cancel();
        }
        let Ok(output) = Output::new(&dest, profile) else {
            #[cfg(feature = "smoke")]
            eprintln!("Manual transfer destination unavailable");
            return self.end(Phase::Failed);
        };
        let Some(decision) = self.decision.take() else {
            return self.end(Phase::Failed);
        };
        if decision.approve(output.path()).is_err() {
            let _ = unsafe { self.operation.Cancel() };
            return self.end(Phase::Failed);
        }
        self.start = Instant::now();
        self.output = Some(output);
        #[cfg(feature = "smoke")]
        eprintln!("Manual transfer destination approved");
        self.status.phase = Phase::Saving;
    }

    pub(super) fn cancel(&mut self) {
        match self.status.phase {
            Phase::Review | Phase::Choosing => self.end(Phase::Cancelled),
            Phase::Saving => {
                self.status.phase = Phase::Cancelling;
                self.start = Instant::now();
                let _ = unsafe { self.operation.Cancel() };
            }
            _ => {}
        }
    }

    pub(super) fn poll(&mut self, document: u64) {
        if !self.active() {
            return;
        }
        let review = self.status.phase == Phase::Review;
        if review && (document != self.document || self.start.elapsed() > Duration::from_secs(120))
        {
            self.cancel();
            return;
        }
        let mut n = 0;
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        unsafe {
            if self.operation.BytesReceived(&mut n).is_err()
                || self.operation.State(&mut state).is_err()
                || n < 0
            {
                let _ = self.operation.Cancel();
                return self.end(Phase::Failed);
            }
        }
        self.status.received = n as u64;
        self.status.total = total(&self.operation).or(self.status.total);
        if self.status.phase == Phase::Cancelling {
            if state != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
                || self.start.elapsed() > Duration::from_secs(10)
            {
                self.end(Phase::Cancelled);
            }
            return;
        }
        if self.status.received > MAX_BYTES || self.status.total.is_some_and(|v| v > MAX_BYTES) {
            let _ = unsafe { self.operation.Cancel() };
            return self.end(Phase::Failed);
        }
        if review || state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
            return;
        }
        let valid = state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED
            && self.status.total.is_none_or(|v| v == self.status.received)
            && self
                .output
                .take()
                .is_some_and(|out| out.publish(self.status.received).is_ok());
        self.end(if valid { Phase::Done } else { Phase::Failed });
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.active() {
            self.cancel();
            self.busy.set(false);
        }
    }
}

fn choose(view: &WebView, name: &str) -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    for (dst, c) in path.iter_mut().zip(name.encode_utf16()) {
        *dst = c;
    }
    let title: Vec<u16> = "Save download as a new file\0".encode_utf16().collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: view.hwnd().0,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY
            | OFN_NODEREFERENCELINKS
            | OFN_DONTADDTORECENT
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return None;
    }
    let length = path.iter().position(|c| *c == 0)?;
    Some(OsString::from_wide(&path[..length]).into())
}
