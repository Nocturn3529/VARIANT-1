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
