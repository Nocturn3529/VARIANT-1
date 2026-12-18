use crate::artifacts::files::Directory;
use anyhow::{ensure, Context, Result};
use std::{fs::File, io::Read, path::Path};

const INVALID: &str = "Select a trusted system Chromium executable or clear the custom path.";

#[cfg(target_os = "macos")]
fn installed(value: &str) -> bool {
    [
        "Google Chrome",
        "Google Chrome for Testing",
        "Chromium",
        "Microsoft Edge",
        "Brave Browser",
    ]
    .iter()
    .any(|name| value == format!("/Applications/{name}.app/Contents/MacOS/{name}"))
}

#[cfg(target_os = "linux")]
fn installed(value: &str) -> bool {
    matches!(
        value,
        "/usr/lib/chromium/chromium"
            | "/usr/lib64/chromium/chromium"
            | "/usr/lib/chromium-browser/chromium-browser"
            | "/opt/google/chrome/chrome"
            | "/opt/microsoft/msedge/msedge"
            | "/opt/brave.com/brave/brave"
    )
}

#[cfg(windows)]
fn installed(value: &str) -> bool {
    [r"C:\Program Files", r"C:\Program Files (x86)"]
        .iter()
        .any(|root| {
            [
                r"Google\Chrome\Application\chrome.exe",
                r"Chromium\Application\chrome.exe",
                r"Microsoft\Edge\Application\msedge.exe",
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
            ]
            .iter()
            .any(|name| value.eq_ignore_ascii_case(&format!(r"{root}\{name}")))
        })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn installed(_: &str) -> bool {
    false
}

#[cfg(unix)]
fn open(path: &Path) -> Result<File> {
    use std::os::unix::fs::MetadataExt;
    let mut dir = Directory::open(Path::new("/"), false)?;
    for part in path.parent().context(INVALID)?.iter().skip(1) {
        dir = dir.child(part, false)?;
        let info = dir.fd.metadata()?;
        let admin =
            cfg!(target_os = "macos") && dir.path == Path::new("/Applications") && info.gid() == 80;
        ensure!(
            info.uid() == 0 && info.mode() & 0o002 == 0 && (admin || info.mode() & 0o020 == 0),
            INVALID
        );
    }
    let file = dir.read(path.file_name().context(INVALID)?)?;
    let info = file.metadata()?;
    ensure!(
        info.uid() == 0
            && info.nlink() == 1
            && info.mode() & 0o6022 == 0
            && info.mode() & 0o111 != 0,
        INVALID
    );
    Ok(file)
}

#[cfg(windows)]
fn open(path: &Path) -> Result<File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let dir = Directory::open(path.parent().context(INVALID)?, false)?;
    let file = dir.read(path.file_name().context(INVALID)?)?;
    let mut info = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
            && info.nNumberOfLinks == 1,
        INVALID
    );
    Ok(file)
}

fn native(mut file: File) -> Result<bool> {
    if file.metadata()?.len() < 4096 {
        return Ok(false);
    }
    let mut bytes = [0; 64];
    file.read_exact(&mut bytes)?;
    #[cfg(windows)]
    {
        use std::io::{Seek, SeekFrom};
        let offset = u32::from_le_bytes(bytes[60..].try_into().unwrap());
        ensure!(
            bytes.starts_with(b"MZ") && (64..=1_048_576).contains(&offset),
            INVALID
        );
        file.seek(SeekFrom::Start(offset.into()))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes.starts_with(b"PE\0\0"))
    }
    #[cfg(unix)]
    {
        if cfg!(target_os = "macos") {
            Ok(matches!(
                u32::from_be_bytes(bytes[..4].try_into().unwrap()),
                0xcffaedfe | 0xfeedfacf | 0xcafebabe | 0xcafebabf
            ))
        } else {
            Ok(bytes.starts_with(b"\x7fELF"))
        }
    }
}

pub(super) fn validate(value: &str) -> Result<()> {
    ensure!(
        installed(value) && open(Path::new(value)).and_then(native).unwrap_or(false),
        INVALID
    );
    Ok(())
}
