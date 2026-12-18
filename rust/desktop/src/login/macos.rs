use super::{Change, Config, Control, Login, State};
use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};
use objc2_foundation::{NSBundle, NSString, NSUserDefaults};
use std::path::Path;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

pub(super) struct System {
    hidden_key: Retained<NSString>,
}

impl System {
    pub(super) fn for_app(config: &Config) -> Option<Self> {
        if !config.standard_bundle() {
            return None;
        }
        let bundle = NSBundle::mainBundle();
        let path = bundle.bundlePath().to_string();
        if bundle.bundleIdentifier()?.to_string() != "app.variant1.desktop.native"
            || Path::new(&path).join("Contents/Resources") != config.root
        {
            return None;
        }
        let digest = crate::review::sha256(path.as_bytes());
        Some(Self {
            hidden_key: NSString::from_str(&format!("StartInMenuBar-{digest}")),
        })
    }

    pub(super) fn hidden(&self) -> bool {
        NSUserDefaults::standardUserDefaults().boolForKey(&self.hidden_key)
    }
}

fn service() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"SMAppService")?;
    unsafe { msg_send![class, mainAppService] }
}

fn status(value: isize) -> Login {
    match value {
        0 => Login::Off,
        1 => Login::On,
        2 => Login::Approval,
        _ => Login::Unavailable,
    }
}

impl Control for System {
    fn read(&self) -> State {
        State {
            login: service().map_or(Login::Unavailable, |app| {
                status(unsafe { msg_send![&*app, status] })
            }),
            hidden: self.hidden(),
        }
    }

    fn apply(&self, change: Change) -> bool {
        match change {
            Change::Register | Change::Unregister => {
                let Some(app) = service() else { return false };
                let error = std::ptr::null_mut::<*mut AnyObject>();
                unsafe {
                    if change == Change::Register {
                        msg_send![&*app, registerAndReturnError: error]
                    } else {
                        msg_send![&*app, unregisterAndReturnError: error]
                    }
                }
            }
            Change::Hide | Change::Show => {
                NSUserDefaults::standardUserDefaults()
                    .setBool_forKey(change == Change::Hide, &self.hidden_key);
                true
            }
        }
    }
}

#[test]
fn only_known_service_states_offer_login_changes() {
    for (code, expected) in [
        (0, Login::Off),
        (1, Login::On),
        (2, Login::Approval),
        (3, Login::Unavailable),
        (-1, Login::Unavailable),
    ] {
        assert_eq!(status(code), expected);
    }
}
