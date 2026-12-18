use std::io;

pub(super) fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Choose a regular file or folder inside a local project.",
    )
}

pub(super) fn safe(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '/' | '\\' | ':' | '"' | '<' | '>' | '|' | '?' | '*' |
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return false;
    }
    !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|index| {
            matches!(
                index,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub(super) fn parts(path: &str) -> io::Result<Vec<&str>> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.split(['\\', '/'])
        .map(|name| safe(name).then_some(name).ok_or_else(invalid))
        .collect()
}

#[cfg(any(windows, test))]
pub(super) fn attachment_path(path: &str) -> io::Result<(char, Vec<&str>)> {
    if path.ends_with(['\\', '/']) {
        return Err(invalid());
    }
    drive(path)
}

pub(super) fn drive(root: &str) -> io::Result<(char, Vec<&str>)> {
    let bytes = root.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'/' | b'\\')
    {
        return Err(invalid());
    }
    let components = &root[3..];
    Ok((
        char::from(bytes[0].to_ascii_uppercase()),
        parts(components.strip_suffix(['\\', '/']).unwrap_or(components))?,
    ))
}

fn drive_root(path: &str) -> bool {
    !matches!(path.as_bytes().get(3), Some(b'/' | b'\\')) && drive(path).is_ok()
}

pub fn is_windows_project_path(path: &str) -> bool {
    let unc = if let Some(full) = path.strip_prefix(r"\\?\") {
        if full.contains('/') {
            return false;
        }
        if !full
            .get(..4)
            .is_some_and(|name| name.eq_ignore_ascii_case(r"UNC\"))
        {
            return drive_root(full);
        }
        &full[4..]
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        unc
    } else {
        return drive_root(path);
    };
    let mut parts = unc.strip_suffix('\\').unwrap_or(unc).split('\\');
    parts.next().is_some_and(safe)
        && parts.next().is_some_and(|share| {
            safe(share)
                && !["pipe", "mailslot", "ipc$"]
                    .iter()
                    .any(|s| share.eq_ignore_ascii_case(s))
        })
        && parts.all(safe)
}

#[cfg(test)]
mod projects {
    use super::is_windows_project_path;

    #[test]
    fn recognizes_only_absolute_filesystem_paths_without_opening_them() {
        for path in [
            r"C:\",
            "d:/Tools/new",
            r"C:\my project\日本",
            r"\\?\D:\Demo\",
            r"\\shares\Public",
            r"\\?\unc\SERVER\workspace$\src",
            r"\\?\UNC\server\share",
        ] {
            assert!(is_windows_project_path(path), "{path}");
        }
        for path in [
            "",
            "docs",
            "C:",
            r"\file",
            "D:folder",
            r"D:\\folder",
            "D:/x/../y",
            "C:/./tool",
            "C:/tool:stream",
            "C:/bad*/x",
            "C:/bad ",
            r"C:\COM1.txt",
            r"\\?\C:relative",
            r"\\.\PhysicalDrive0",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1",
            r"\\server",
            r"\\server\",
            r"\\server\pipe\p",
            r"\\server\IPC$",
            r"\\server\\share",
            r"\\server\share\..",
            r"\\?\UNC\host",
            r"\\?\unc\server\share\foo:bar",
            "/usr/bin",
            "//server/share",
            "C:/a\0b",
            "C:/a\u{202e}b",
        ] {
            assert!(!is_windows_project_path(path), "{path}");
        }
    }
}
