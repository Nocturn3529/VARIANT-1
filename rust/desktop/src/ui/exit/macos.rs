// AppKit sends menu, Dock and Command-Q termination to the application
// delegate before egui gets a key or a window-close event. Cancel the native
// operation and ask the root viewport to use its ordinary exit review.
use objc2::{
    MainThreadMarker, ffi,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply as Reply};
use std::cell::Cell;

thread_local! {
    static REQUEST: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn take_request() -> bool {
    REQUEST.with(|pending| pending.replace(false))
}

extern "C-unwind" fn request(_delegate: &AnyObject, _cmd: Sel, _sender: &AnyObject) -> Reply {
    // Don't re-enter the event loop from an AppKit callback. Focus::poll
    // schedules the next root logic pass even for a minimized window.
    let _ = REQUEST.try_with(|pending| pending.set(true));
    Reply::TerminateCancel
}

fn install_on(class: &AnyClass) -> bool {
    let selector = sel!(applicationShouldTerminate:);
    if class.instance_method(selector).is_some() {
        return false;
    }
    type Handler = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> Reply;
    // SAFETY: The delegate is a registered class. This optional method is
    // absent, and class_addMethod never replaces an existing implementation.
    // On 64-bit macOS the protocol returns NSUInteger and accepts the sender
    // after self and _cmd. The function has exactly that ABI for its lifetime.
    unsafe {
        ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            std::mem::transmute::<Handler, Imp>(request),
            c"Q@:@".as_ptr(),
        )
        .as_bool()
    }
}

pub(crate) fn install_quit() -> Result<(), &'static str> {
    const ERROR: &str = "Could not install the macOS quit confirmation.";
    let app = NSApplication::sharedApplication(MainThreadMarker::new().ok_or(ERROR)?);
    let delegate = app.delegate().ok_or(ERROR)?;
    let object: &AnyObject = (*delegate).as_ref();
    // winit requires its own delegate identity for event dispatch. Do not
    // replace the delegate or change an unknown implementation.
    let class = object.class();
    if class.name() != c"WinitApplicationDelegate" || !install_on(class) {
        return Err(ERROR);
    }
    // Refresh AppKit's cached optional selectors, retaining the same delegate.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::review::{Local, Review};
    use super::*;
    use objc2::{ClassType, define_class, msg_send};
    use objc2_foundation::NSObject;
    use std::time::Instant;

    define_class!(
        #[unsafe(super = NSObject)]
        #[name = "Variant1SyntheticQuitDelegate"]
        struct Delegate;
    );

    #[test]
    fn native_selector_coalesces_and_only_review_can_close_the_root() {
        // No NSApplication, OS quit request, windows, or real delegate.
        let delegate: objc2::rc::Retained<Delegate> = unsafe { msg_send![Delegate::class(), new] };
        assert!(install_on(Delegate::class()));
        assert!(!install_on(Delegate::class()));
        let local = Local {
            files: 1,
            drafts: 1,
            detached: 1,
            ..Default::default()
        };
        let mut review = Review::default();
        for confirm in [false, true] {
            for _ in 0..2 {
                let decision: Reply =
                    unsafe { msg_send![&*delegate, applicationShouldTerminate: &*delegate] };
                assert_eq!(decision, Reply::TerminateCancel);
            }
            assert!(take_request());
            assert!(!take_request());
            review.begin(1, "chat", local, Some(false), Instant::now());
            assert!(review.report().is_some() && !review.send_close());
            if confirm {
                review.confirm(local);
                assert!(review.send_close());
                assert!(!review.send_close());
            } else {
                review.cancel();
                assert!(!review.active() && !review.send_close());
            }
        }
    }
}
