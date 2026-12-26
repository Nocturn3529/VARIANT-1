use eframe::egui::Context;
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::Sel, sel,
};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags as Flags, NSEventType, NSMenu, NSMenuItem,
    NSResponder, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSString};
use std::{
    cell::OnceCell,
    panic::{AssertUnwindSafe, catch_unwind},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Shortcut(u16),
    Edit(u16, Sel),
    System(Sel),
}

type Entry = (&'static str, &'static str, &'static str, Flags, Action);

fn entries() -> Vec<Entry> {
    use Action::*;
    let cmd = Flags::Command;
    let shift = cmd | Flags::Shift;
    vec![
        ("App", "Settings…", ",", cmd, Shortcut(43)),
        ("File", "New Chat", "n", cmd, Shortcut(45)),
        ("File", "Reopen Closed Tab", "t", shift, Shortcut(17)),
        ("File", "Close Tab", "w", cmd, Shortcut(13)),
        (
            "File",
            "Close Window",
            "w",
            shift,
            System(sel!(performClose:)),
        ),
        ("Edit", "Undo", "z", cmd, Edit(6, sel!(undo:))),
        ("Edit", "Redo", "z", shift, Edit(6, sel!(redo:))),
        ("Edit", "Cut", "x", cmd, Edit(7, sel!(cut:))),
        ("Edit", "Copy", "c", cmd, Edit(8, sel!(copy:))),
        ("Edit", "Paste", "v", cmd, Edit(9, sel!(paste:))),
        ("Edit", "Select All", "a", cmd, Edit(0, sel!(selectAll:))),
        ("View", "Command Palette…", "k", cmd, Shortcut(40)),
        ("View", "Toggle Sidebar", "b", cmd, Shortcut(11)),
        (
            "View",
            "Toggle Right Panel",
            "b",
            cmd | Flags::Option,
            Shortcut(11),
        ),
        ("View", "Files", "j", cmd, Shortcut(38)),
        ("View", "Terminal", "`", Flags::Control, Shortcut(50)),
        ("View", "Review", "g", cmd, Shortcut(5)),
        ("View", "Browser", "l", shift, Shortcut(37)),
        (
            "View",
            "Full Screen",
            "f",
            cmd | Flags::Control,
            System(sel!(toggleFullScreen:)),
        ),
        (
            "Window",
            "Minimize",
            "m",
            cmd,
            System(sel!(performMiniaturize:)),
        ),
        (
            "Window",
            "Zoom",
            "",
            Flags::empty(),
            System(sel!(performZoom:)),
        ),
        (
            "Window",
            "Bring All to Front",
            "",
            Flags::empty(),
            System(sel!(arrangeInFront:)),
        ),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Key(u16),
    Responder(Sel),
}

fn route(action: Action, canvas: bool, blocked: bool) -> Option<Route> {
    match action {
        Action::Edit(code, _) | Action::Shortcut(code) if canvas && !blocked => {
            Some(Route::Key(code))
        }
        Action::Edit(_, selector) if !canvas => Some(Route::Responder(selector)),
        _ => None,
    }
}

fn destination(
    app: &NSApplication,
    action: Action,
) -> Option<(Retained<NSWindow>, Retained<NSResponder>, Route)> {
    let window = app.keyWindow()?;
    if !app.isActive() || !window.isKeyWindow() || !window.isVisible() {
        return None;
    }
    let responder = window.firstResponder()?;
    let canvas = responder.class().name() == c"WinitView";
    let blocked = app.modalWindow().is_some() || window.attachedSheet().is_some();
    let route = route(action, canvas, blocked)?;
    Some((window, responder, route))
}

fn matches_shortcut(actual: Flags, expected: Flags) -> bool {
    let mask = Flags::Command | Flags::Control | Flags::Shift | Flags::Option;
    (actual & mask) == expected
}

fn shortcut(
    app: &NSApplication,
    window: &NSWindow,
    view: &NSResponder,
    code: u16,
    key: &str,
    flags: Flags,
) {
    let current = app.currentEvent();
    if let Some(event) = current.as_ref()
        && event.r#type() == NSEventType::KeyDown
        && event.windowNumber() == window.windowNumber()
        && matches_shortcut(event.modifierFlags(), flags)
        && event
            .charactersIgnoringModifiers()
            .is_some_and(|s| s.to_string().eq_ignore_ascii_case(key))
    {
        view.keyDown(event);
        return;
    }
    let text = NSString::from_str(key);
    let make = |kind, modifiers| {
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, NSPoint::new(0., 0.), modifiers, current.as_ref().map_or(0., |e| e.timestamp()),
            window.windowNumber(), None, &text, &text, false, code,
        )
    };
    if let (Some(down), Some(up)) = (
        make(NSEventType::KeyDown, flags),
        make(NSEventType::KeyUp, NSEvent::modifierFlags_class()),
    ) {
        view.keyDown(&down);
        view.keyUp(&up);
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "Variant1MainMenuTarget"]
    #[ivars = Vec<Entry>]
    struct Target;

    impl Target {
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            catch_unwind(AssertUnwindSafe(|| self.command(item, false))).unwrap_or(false)
        }

        #[unsafe(method(variantMenuCommand:))]
        fn invoke(&self, item: &NSMenuItem) {
            let _ = catch_unwind(AssertUnwindSafe(|| self.command(item, true)));
        }
    }
);

impl Target {
    fn command(&self, item: &NSMenuItem, perform: bool) -> bool {
        let Some(&(_, _, key, flags, action)) = self.ivars().get(item.tag() as usize) else {
            return false;
        };
        let app = NSApplication::sharedApplication(self.mtm());
        let Some((window, responder, dest)) = destination(&app, action) else {
            return false;
        };
        if perform {
            match dest {
                Route::Key(code) => shortcut(&app, &window, &responder, code, key, flags),
                Route::Responder(selector) => unsafe {
                    return responder.tryToPerform_with(selector, Some(item));
                },
            }
        }
        true
    }

    fn add_items(&self, menu: &NSMenu, group: &str) {
        for (index, &(section, title, key, flags, action)) in self.ivars().iter().enumerate() {
            if section != group {
                continue;
            }
            if matches!(
                title,
                "Cut" | "Toggle Sidebar" | "Files" | "Full Screen" | "Bring All to Front"
            ) {
                menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
            }
            let selector = match action {
                Action::System(selector) => selector,
                _ => sel!(variantMenuCommand:),
            };
            let item = unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm()),
                    &NSString::from_str(title),
                    Some(selector),
                    &NSString::from_str(key),
                );
                if !matches!(action, Action::System(_)) {
                    item.setTag(index as isize);
                    item.setTarget(Some(self));
                }
                item
            };
            item.setKeyEquivalentModifierMask(flags);
            if group == "App" {
                menu.insertItem_atIndex(&item, menu.numberOfItems().min(1));
            } else {
                menu.addItem(&item);
            }
        }
    }
}

thread_local! {
    static TARGET: OnceCell<Retained<Target>> = const { OnceCell::new() };
}

pub(super) fn install(_ctx: &Context) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(bar) = app.mainMenu() else {
        return;
    };
    TARGET.with(|slot| {
        slot.get_or_init(|| {
            let allocated = Target::alloc(mtm).set_ivars(entries());
            let target: Retained<Target> = unsafe { msg_send![super(allocated), init] };
            if bar.numberOfItems() > 0
                && let Some(app_menu) = bar.itemAtIndex(0).and_then(|item| item.submenu())
            {
                target.add_items(&app_menu, "App");
            }
            for name in ["File", "Edit", "View", "Window"] {
                let title = NSString::from_str(name);
                if bar.itemWithTitle(&title).is_some() {
                    continue;
                }
                let submenu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
                target.add_items(&submenu, name);
                let root = NSMenuItem::new(mtm);
                root.setTitle(&title);
                root.setSubmenu(Some(&submenu));
                bar.addItem(&root);
                if name == "Window" {
                    app.setWindowsMenu(Some(&submenu));
                }
            }
            target
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_uses_one_focused_responder_or_the_existing_keyboard_path() {
        for (group, _, _, _, action) in entries() {
            if let Action::Edit(code, selector) = action {
                assert_eq!(
                    route(action, false, false),
                    Some(Route::Responder(selector))
                );
                assert_eq!(route(action, true, false), Some(Route::Key(code)));
                assert_eq!(route(action, true, true), None);
            } else if group != "Edit" {
                assert_eq!(route(action, false, false), None);
                assert_eq!(route(action, true, true), None);
            }
        }
    }

    #[test]
    fn menu_tracking_keys_are_not_forwarded_as_text_or_different_commands() {
        assert!(!matches_shortcut(Flags::empty(), Flags::Command));
        assert!(!matches_shortcut(
            Flags::Command | Flags::Shift,
            Flags::Command
        ));
        assert!(!matches_shortcut(
            Flags::Command,
            Flags::Command | Flags::Option
        ));
        assert!(matches_shortcut(
            Flags::CapsLock | Flags::Command,
            Flags::Command
        ));
        assert!(matches_shortcut(Flags::Control, Flags::Control));
    }

    #[test]
    fn close_and_quit_preserve_native_review_and_shortcuts_are_unique() {
        let mut shortcuts = std::collections::HashSet::new();
        let mut groups = std::collections::HashSet::new();
        for (group, _, key, flags, action) in entries() {
            groups.insert(group);
            if !key.is_empty() {
                assert!(shortcuts.insert((flags, key)));
            }
            if let Action::System(selector) = action {
                assert_ne!(selector, sel!(close));
                assert_ne!(selector, sel!(terminate:));
            }
            if key == "w" && flags == Flags::Command | Flags::Shift {
                assert_eq!(action, Action::System(sel!(performClose:)));
            }
            if key == "w" && flags == Flags::Command {
                assert!(matches!(action, Action::Shortcut(_)));
            }
        }
        assert!(
            ["File", "Edit", "View", "Window"]
                .iter()
                .all(|group| groups.contains(group))
        );
        assert!(shortcuts.contains(&(Flags::Command, "w")));
        assert!(shortcuts.contains(&(Flags::Command | Flags::Shift, "w")));
        assert!(!shortcuts.contains(&(Flags::Command, "q")));
    }
}
