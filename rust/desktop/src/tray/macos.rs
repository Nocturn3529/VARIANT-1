use super::Action;
use eframe::egui::{Context, ViewportId};
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject, sel,
};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{MainThreadMarker, NSObject, ns_string};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
};

const UNAVAILABLE: &str = "macOS could not add the menu bar item.";

struct State {
    pending: Cell<Option<Action>>,
    context: Context,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "Variant1DesktopMenuTarget"]
    #[ivars = State]
    struct Target;

    impl Target {
        #[unsafe(method(variantShow:))]
        fn show(&self, _sender: Option<&AnyObject>) {
            self.queue(Action::Show);
        }

        #[unsafe(method(variantSettings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            self.queue(Action::Settings);
        }

        #[unsafe(method(variantLiveLogs:))]
        fn live_logs(&self, _sender: Option<&AnyObject>) {
            self.queue(Action::LiveLogs);
        }

        #[unsafe(method(variantQuit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.queue(Action::Quit);
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker, context: Context) -> Retained<Self> {
        let target = Self::alloc(mtm).set_ivars(State {
            pending: Cell::new(None),
            context,
        });
        unsafe { msg_send![super(target), init] }
    }

    fn queue(&self, action: Action) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            action.enqueue(&self.ivars().pending);
            self.ivars().context.request_repaint_of(ViewportId::ROOT);
        }));
    }
}

pub(super) struct Item {
    status: Retained<NSStatusItem>,
    target: Retained<Target>,
}

impl Item {
    pub(super) fn install(ctx: &Context) -> Result<Self, &'static str> {
        let mtm = MainThreadMarker::new().ok_or(UNAVAILABLE)?;
        let item = Self {
            status: NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength),
            target: Target::new(mtm, ctx.clone()),
        };
        let button = item.status.button(mtm).ok_or(UNAVAILABLE)?;
        button.setTitle(ns_string!("V1"));
        button.setToolTip(Some(ns_string!("VARIANT-1")));
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("VARIANT-1"));
        for (title, selector) in [
            (ns_string!("Show VARIANT-1"), sel!(variantShow:)),
            (ns_string!("Settings…"), sel!(variantSettings:)),
            (ns_string!("Live Logs…"), sel!(variantLiveLogs:)),
            (ns_string!("Quit VARIANT-1"), sel!(variantQuit:)),
        ] {
            let option = unsafe {
                let option = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    title,
                    Some(selector),
                    ns_string!(""),
                );
                option.setTarget(Some(&item.target));
                option
            };
            menu.addItem(&option);
        }
        item.status.setMenu(Some(&menu));
        Ok(item)
    }

    pub(super) fn poll(&mut self) -> Option<Action> {
        self.target.ivars().pending.take()
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        self.status.setMenu(None);
        NSStatusBar::systemStatusBar().removeStatusItem(&self.status);
    }
}
