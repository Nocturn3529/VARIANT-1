use std::{env, ffi::OsString};

pub(super) fn enabled(bundled: bool, smoke: bool) -> bool {
    bundled && !smoke
}

pub(super) fn desktop() -> bool {
    let args: Vec<_> = env::args_os().skip(1).collect();
    platform(&args)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn silent() -> bool {
    use rustix::fs::fstat;
    use std::io::{stderr, stdin, stdout};
    null_streams([fstat(stdin()), fstat(stdout()), fstat(stderr())])
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn null_streams(streams: [rustix::io::Result<rustix::fs::Stat>; 3]) -> bool {
    use rustix::fs::{FileType, stat};
    let Ok(null) = stat("/dev/null") else {
        return false;
    };
    FileType::from_raw_mode(null.st_mode).is_char_device()
        && streams.into_iter().all(|stream| {
            stream.is_ok_and(|info| {
                FileType::from_raw_mode(info.st_mode).is_char_device()
                    && (info.st_dev, info.st_ino, info.st_rdev)
                        == (null.st_dev, null.st_ino, null.st_rdev)
            })
        })
}

#[cfg(target_os = "macos")]
fn platform(args: &[OsString]) -> bool {
    silent()
        && finder(
            args,
            env::var("__CFBundleIdentifier").ok().as_deref(),
            env::var("XPC_SERVICE_NAME").ok().as_deref(),
            env::var("LaunchInstanceID").ok().as_deref(),
        )
}

#[cfg(any(target_os = "macos", test))]
fn finder(
    args: &[OsString],
    bundle: Option<&str>,
    service: Option<&str>,
    instance: Option<&str>,
) -> bool {
    if bundle != Some("app.variant1.desktop.native") {
        return false;
    }
    if !args.is_empty() {
        return crate::host::process_serial(args);
    }
    if let Some(service) = service {
        return service
            .strip_prefix("application.app.variant1.desktop.native.")
            .and_then(|suffix| suffix.split_once('.'))
            .is_some_and(|(a, b)| {
                [a, b]
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            });
    }
    instance.is_some_and(|s| s.len() == 36 && uuid::Uuid::try_parse(s).is_ok_and(|id| !id.is_nil()))
}

#[cfg(target_os = "linux")]
fn platform(args: &[OsString]) -> bool {
    silent()
        && gio(
            args,
            env::var("GIO_LAUNCHED_DESKTOP_FILE").ok().as_deref(),
            env::var("GIO_LAUNCHED_DESKTOP_FILE_PID").ok().as_deref(),
            std::process::id(),
            ["WAYLAND_DISPLAY", "DISPLAY"]
                .iter()
                .any(|key| env::var_os(key).is_some_and(|s| !s.is_empty())),
        )
}

#[cfg(any(target_os = "linux", test))]
fn gio(
    args: &[OsString],
    file: Option<&str>,
    pid: Option<&str>,
    current: u32,
    display: bool,
) -> bool {
    args.is_empty()
        && display
        && pid == Some(&current.to_string())
        && file.is_some_and(|path| {
            path.starts_with('/')
                && path.rsplit('/').next().is_some_and(|name| {
                    name.strip_suffix(".desktop")
                        .is_some_and(|stem| !stem.is_empty())
                })
        })
}

#[cfg(windows)]
fn platform(args: &[OsString]) -> bool {
    use windows_sys::Win32::{
        System::{
            Console::{
                GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
                STD_OUTPUT_HANDLE,
            },
            Threading::{
                GetStartupInfoW, STARTF_TITLEISAPPID, STARTF_TITLEISLINKNAME, STARTF_USESHOWWINDOW,
                STARTF_USESTDHANDLES, STARTUPINFOW,
            },
        },
        UI::WindowsAndMessaging::GetShellWindow,
    };
    let mut info = STARTUPINFOW::default();
    unsafe { GetStartupInfoW(&mut info) };
    let source = info.dwFlags & (STARTF_TITLEISAPPID | STARTF_TITLEISLINKNAME);
    let title =
        !info.lpTitle.is_null() && matches!(source, STARTF_TITLEISAPPID | STARTF_TITLEISLINKNAME);
    let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .map(|kind| unsafe { GetStdHandle(kind) }.is_null());
    explorer(
        args,
        !unsafe { GetShellWindow() }.is_null() && unsafe { GetConsoleWindow() }.is_null(),
        title,
        info.dwFlags & STARTF_USESTDHANDLES != 0,
        (info.dwFlags & STARTF_USESHOWWINDOW != 0).then_some(info.wShowWindow),
        handles,
    )
}

#[cfg(any(windows, test))]
fn explorer(
    args: &[OsString],
    shell: bool,
    launch_title: bool,
    redirected: bool,
    show: Option<u16>,
    absent: [bool; 3],
) -> bool {
    args.is_empty()
        && shell
        && launch_title
        && !redirected
        && !matches!(show, Some(0))
        && absent == [true; 3]
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn platform(_: &[OsString]) -> bool {
    false
}

#[cfg(test)]
mod tests;
