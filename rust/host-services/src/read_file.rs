use memchr::memchr2;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::io::{self, Read};

#[derive(Default)]
struct Window {
    offset: u64,
    limit: u64,
    display_limit: usize,
    lines: u64,
    selected_lines: u64,
    selected: Vec<u8>,
    last_line_end: usize,
    byte_limited: bool,
    oversized_first: bool,
    unfinished: bool,
}

impl Window {
    fn part(&mut self, bytes: &[u8], end: bool) {
        if !self.byte_limited && self.lines + 1 >= self.offset && self.selected_lines < self.limit {
            let room = self.display_limit - self.selected.len();
            if bytes.len() > room {
                self.byte_limited = true;
                if self.selected_lines == 0 {
                    let mut n = room;
                    while n > 0 && bytes[n] & 0xc0 == 0x80 {
                        n -= 1;
                    }
                    self.selected.extend_from_slice(&bytes[..n]);
                    self.selected_lines = 1;
                    self.oversized_first = true;
                } else {
                    self.selected.truncate(self.last_line_end);
                }
            } else {
                self.selected.extend_from_slice(bytes);
                if end {
                    self.selected_lines += 1;
                    self.last_line_end = self.selected.len();
                }
            }
        }
        self.unfinished = !end;
        self.lines += u64::from(end);
    }

    fn push(&mut self, mut bytes: &[u8]) {
        while let Some(i) = memchr2(b'\r', b'\n', bytes) {
            let n = i + 1 + usize::from(bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n'));
            self.part(&bytes[..n], true);
            bytes = &bytes[n..];
        }
        if !bytes.is_empty() {
            self.part(bytes, false);
        }
    }
}

fn split_at_boundary(bytes: &[u8]) -> usize {
    if bytes.last() == Some(&b'\r') {
        return bytes.len() - 1;
    }
    for i in (bytes.len().saturating_sub(3)..bytes.len()).rev() {
        if bytes[i] & 0xc0 != 0x80 {
            if std::str::from_utf8(&bytes[i..]).is_err_and(|err| err.error_len().is_none()) {
                return i;
            }
            break;
        }
    }
    bytes.len()
}

#[derive(Debug)]
pub struct Snapshot {
    pub selected: Vec<u8>,
    pub full: Option<Vec<u8>>,
    pub total_lines: u64,
    pub selected_lines: u64,
    pub source: [u8; 32],
    pub decoded: [u8; 32],
    pub byte_limited: bool,
    pub oversized_first: bool,
}

pub fn read_snapshot(
    mut file: impl Read,
    offset: u64,
    limit: u64,
    display_limit: usize,
    artifact_limit: usize,
    complete: bool,
) -> io::Result<Snapshot> {
    if offset == 0 || limit == 0 || (complete && offset != 1) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut window = Window {
        offset,
        limit,
        display_limit,
        ..Window::default()
    };
    let mut full = complete.then(Vec::new);
    let mut raw_hash = Sha256::new();
    let mut decoded_hash = None;
    let mut buffer = vec![0; 128 * 1024];
    let mut held = 0;
    loop {
        let n = match file.read(&mut buffer[held..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(|_| io::Error::other("file scan failed"))?,
        };
        let len = held + n;
        let end = if n == 0 {
            len
        } else {
            split_at_boundary(&buffer[..len])
        };
        let raw = &buffer[..end];
        let text = String::from_utf8_lossy(raw);
        if decoded_hash.is_none() && matches!(text, Cow::Owned(_)) {
            decoded_hash = Some(raw_hash.clone());
        }
        raw_hash.update(raw);
        if let Some(hash) = &mut decoded_hash {
            hash.update(text.as_bytes());
        }
        window.push(text.as_bytes());
        if let Some(output) = &mut full {
            if text.len() > artifact_limit - output.len() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            output
                .try_reserve(text.len())
                .map_err(|_| io::Error::other("file scan failed"))?;
            output.extend_from_slice(text.as_bytes());
        }
        if n == 0 {
            break;
        }
        buffer.copy_within(end..len, 0);
        held = len - end;
    }
    if window.unfinished {
        window.part(&[], true);
    }
    let source = raw_hash.finalize().into();
    Ok(Snapshot {
        selected: window.selected,
        full,
        total_lines: window.lines,
        selected_lines: window.selected_lines,
        source,
        decoded: decoded_hash.map_or(source, |hash| hash.finalize().into()),
        byte_limited: window.byte_limited,
        oversized_first: window.oversized_first,
    })
}

#[cfg(test)]
mod tests;
