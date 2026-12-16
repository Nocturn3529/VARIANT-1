mod launch;

#[cfg(target_os = "macos")]
pub(crate) fn desktop_launch() -> bool {
    launch::enabled(cfg!(feature = "bundled"), cfg!(feature = "smoke")) && launch::desktop()
}

#[cfg(test)]
mod tests;
mod window;

use std::panic::{UnwindSafe, catch_unwind};

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Configuration,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Guidance {
    title: &'static str,
    detail: &'static str,
}

impl Phase {
    fn guidance(self, error: &str) -> Guidance {
        match (self, error) {
            (
                Self::Configuration,
                "Set VARIANT1_NATIVE_DATA_DIR to a private absolute directory"
                | "Use an absolute directory for the native profile"
                | "Choose a native profile outside the application directory",
            ) => Guidance {
                title: "Check the profile location",
                detail: "Use a private folder outside the application. If you set VARIANT1_NATIVE_DATA_DIR, use the full path to that folder.",
            },
            (Self::Configuration, _) => Guidance {
                title: "Check the application files",
                detail: "Open VARIANT-1 from its complete installation. If files are missing, reinstall the app and keep your profile folder.",
            },
            (Self::Window, "Could not create the native profile.") => Guidance {
                title: "Couldn’t create the profile",
                detail: "Check that you have space on the drive and permission to create a folder in the profile location.",
            },
            (Self::Window, "This profile is open in another mode") => Guidance {
                title: "This profile is already open",
                detail: "Return to the other VARIANT-1 window. Save your work and quit that copy before switching modes.",
            },
            (
                Self::Window,
                "The existing window did not respond. Check the desktop before reopening this profile.",
            ) => Guidance {
                title: "The open window didn’t respond",
                detail: "Check for a minimized VARIANT-1 window. Give it time to finish its work before trying to open this profile again.",
            },
            (Self::Window, _) => Guidance {
                title: "Couldn’t verify the window",
                detail: "Check for another VARIANT-1 window using this profile. Make sure you can read and write the profile folder.",
            },
        }
    }
}

pub(crate) fn check<T>(result: Result<T, String>, phase: Phase) -> Result<T, String> {
    report(
        result,
        phase,
        || launch::enabled(cfg!(feature = "bundled"), cfg!(feature = "smoke")) && launch::desktop(),
        window::show,
    )
}

fn report<T, R>(
    result: Result<T, String>,
    phase: Phase,
    eligible: impl FnOnce() -> bool + UnwindSafe,
    show: impl FnOnce(Guidance) -> R + UnwindSafe,
) -> Result<T, String> {
    result.inspect_err(|error| {
        let _ = catch_unwind(|| {
            if eligible() {
                let _ = show(phase.guidance(error));
            }
        });
    })
}
