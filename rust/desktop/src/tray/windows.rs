use super::Action;
use eframe::egui::{Context, ViewportId};
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_SETFOCUS, NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconGetRect,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DestroyIcon,
    DestroyMenu, DestroyWindow, GetCursorPos, GetSystemMetrics, HICON, LR_DEFAULTCOLOR, MF_STRING,
    PostMessageW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SM_MENUDROPALIGNMENT,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_NCDESTROY, WM_NULL, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows_sys::core::w;

const CALLBACK: u32 = WM_APP + 19;
const KEY_SELECT: u32 = NIN_SELECT | NINF_KEY;
const ICON: u32 = 1;
const SHOW: usize = 1;
const QUIT: usize = 2;
const SETTINGS: usize = 4;
const LIVE_LOGS: usize = 5;
const UNAVAILABLE: &str = "Windows could not add the notification icon.";

thread_local! {
    static CURRENT: RefCell<Weak<State>> = const { RefCell::new(Weak::new()) };
}

pub(super) struct Item(Rc<State>);

struct State {
    window: HWND,
    icon: HICON,
    shell_restart: u32,
    context: Context,
    pending: Cell<Option<Action>>,
    in_menu: Cell<bool>,
    destroyed: Cell<bool>,
}

fn load_icon() -> HICON {
    const DATA: &[u8] = include_bytes!("../../../../assets/tray/icon_32.png");
    #[repr(align(4))]
    struct Aligned([u8; DATA.len()]);
    static PNG: Aligned = Aligned(*include_bytes!("../../../../assets/tray/icon_32.png"));
    unsafe {
        CreateIconFromResourceEx(
            PNG.0.as_ptr(),
            PNG.0.len() as u32,
            1,
            0x30000,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
    }
}

impl Item {
    pub(super) fn install(ctx: &Context) -> Result<Self, &'static str> {
        if CURRENT.with_borrow(|item| item.upgrade().is_some()) {
            return Err(UNAVAILABLE);
        }
        let shell_restart = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if shell_restart == 0 {
            return Err(UNAVAILABLE);
        }
        let icon = load_icon();
        if icon.is_null() {
            return Err(UNAVAILABLE);
        }
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if window.is_null() {
            unsafe { DestroyIcon(icon) };
            return Err(UNAVAILABLE);
        }
        let item = Self(Rc::new(State {
            window,
            icon,
            shell_restart,
            context: ctx.clone(),
            pending: Cell::new(None),
            in_menu: Cell::new(false),
            destroyed: Cell::new(false),
        }));
        CURRENT.set(Rc::downgrade(&item.0));
        if unsafe { SetWindowSubclass(window, Some(callback), 1, 0) } == 0 || !item.0.add() {
            return Err(UNAVAILABLE);
        }
        Ok(item)
    }

    pub(super) fn poll(&mut self) -> Option<Action> {
        self.0.pending.take()
    }
}

impl State {
    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: ICON,
            ..Default::default()
        }
    }

    fn add(&self) -> bool {
        let mut info = self.data();
        info.hIcon = self.icon;
        info.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        info.uCallbackMessage = CALLBACK;
        for (dst, src) in info.szTip.iter_mut().zip("VARIANT-1".encode_utf16()) {
            *dst = src;
        }
        info.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &info) == 0 {
                return false;
            }
            if Shell_NotifyIconW(NIM_SETVERSION, &info) == 0 {
                Shell_NotifyIconW(NIM_DELETE, &info);
                return false;
            }
        }
        true
    }

    fn menu_position(&self) -> Option<POINT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.window,
            uID: ICON,
            ..Default::default()
        };
        let mut rect = RECT::default();
        if unsafe { Shell_NotifyIconGetRect(&id, &mut rect) } == 0 {
            return Some(POINT {
                x: rect.left,
                y: rect.bottom,
            });
        }
        let mut pt = POINT::default();
        (unsafe { GetCursorPos(&mut pt) } != 0).then_some(pt)
    }

    fn menu(&self) -> Option<Action> {
        let pt = self.menu_position()?;
        let h = self.window;
        let choice = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
                TPM_RIGHTALIGN
            } else {
                0
            };
            let chosen = if AppendMenuW(menu, MF_STRING, SHOW, w!("Show VARIANT-1")) != 0
                && AppendMenuW(menu, MF_STRING, SETTINGS, w!("Settings…")) != 0
                && AppendMenuW(menu, MF_STRING, LIVE_LOGS, w!("Live Logs…")) != 0
                && AppendMenuW(menu, MF_STRING, QUIT, w!("Quit VARIANT-1")) != 0
                && SetForegroundWindow(h) != 0
            {
                TrackPopupMenu(
                    menu,
                    align | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                    pt.x,
                    pt.y,
                    0,
                    h,
                    null(),
                )
            } else {
                0
            };
            DestroyMenu(menu);
            if self.destroyed.get() {
                return None;
            }
            PostMessageW(h, WM_NULL, 0, 0);
            Shell_NotifyIconW(NIM_SETFOCUS, &self.data());
            chosen as usize
        };
        choice_action(choice)
    }

    fn handle(&self, notification: LPARAM) {
        if self.in_menu.get() || self.destroyed.get() {
            return;
        }
        let action = match event(notification) {
            Some(WM_CONTEXTMENU) => {
                self.in_menu.set(true);
                let action = self.menu();
                self.in_menu.set(false);
                action
            }
            Some(NIN_SELECT | KEY_SELECT) => Some(Action::Show),
            _ => None,
        };
        if let Some(action) = action {
            action.enqueue(&self.pending);
            self.context.request_repaint_of(ViewportId::ROOT);
        }
    }
}

fn event(notification: LPARAM) -> Option<u32> {
    let packed = notification as u32;
    ((packed >> 16) == ICON).then_some(packed & 0xffff)
}

fn choice_action(choice: usize) -> Option<Action> {
    match choice {
        SHOW => Some(Action::Show),
        SETTINGS => Some(Action::Settings),
        LIVE_LOGS => Some(Action::LiveLogs),
        QUIT => Some(Action::Quit),
        _ => None,
    }
}

unsafe extern "system" fn callback(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
        let Some(state) = CURRENT
            .try_with(|slot| slot.borrow().upgrade())
            .ok()
            .flatten()
            .filter(|s| s.window == window)
        else {
            return false;
        };
        match message {
            WM_NCDESTROY => {
                state.destroyed.set(true);
                return false;
            }
            WM_CLOSE => {}
            CALLBACK => state.handle(l),
            restart if restart == state.shell_restart => {
                state.add();
            }
            _ => return false,
        }
        true
    }))
    .unwrap_or(false);
    if handled {
        0
    } else {
        unsafe { DefSubclassProc(window, message, w, l) }
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        let s = &self.0;
        let _ = CURRENT.try_with(|slot| slot.replace(Weak::new()));
        unsafe {
            if !s.destroyed.replace(true) {
                Shell_NotifyIconW(NIM_DELETE, &s.data());
                RemoveWindowSubclass(s.window, Some(callback), 1);
                DestroyWindow(s.window);
            }
            DestroyIcon(s.icon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_events_require_this_icon_and_menu_dismissal_has_no_action() {
        for code in [WM_CONTEXTMENU, NIN_SELECT, KEY_SELECT] {
            assert_eq!(event(((ICON << 16) | code) as LPARAM), Some(code));
            assert_eq!(event(code as LPARAM), None);
            assert_eq!(event((((ICON + 1) << 16) | code) as LPARAM), None);
        }
        assert!(choice_action(0).is_none());
        assert!(choice_action(3).is_none());
        assert!(matches!(choice_action(SHOW), Some(Action::Show)));
        assert_eq!(choice_action(SETTINGS), Some(Action::Settings));
        assert_eq!(choice_action(LIVE_LOGS), Some(Action::LiveLogs));
        assert!(matches!(choice_action(QUIT), Some(Action::Quit)));
    }
}
