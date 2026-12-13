use memchr::memchr2;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::panic::catch_unwind;

#[repr(C)]
struct Request {
    handle: isize,
    offset: u64,
    limit: u64,
    display_limit: usize,
    output: *mut u8,
    capacity: usize,
    complete: u8,
}

#[derive(Default)]
#[repr(C)]
struct Summary {
    lines: u64,
    selected_lines: u64,
    selected_bytes: usize,
    written: usize,
    source: [u8; 32],
    decoded: [u8; 32],
    byte_limited: u8,
    oversized_first: u8,
}

struct Window<'a> {
    request: &'a Request,
    summary: Summary,
    selected: Vec<u8>,
    unfinished: bool,
}

impl Window<'_> {
    fn part(&mut self, bytes: &[u8], end: bool) {
        let s = &mut self.summary;
        if s.byte_limited == 0
            && s.lines + 1 >= self.request.offset
            && s.selected_lines < self.request.limit
        {
            let room = self.request.display_limit - self.selected.len();
            if bytes.len() > room {
                s.byte_limited = 1;
                if s.selected_lines == 0 {
                    let mut n = room;
                    while n > 0 && bytes[n] & 0xc0 == 0x80 {
                        n -= 1;
                    }
                    self.selected.extend_from_slice(&bytes[..n]);
                    s.selected_lines = 1;
                    s.selected_bytes = self.selected.len();
                    s.oversized_first = 1;
                } else {
                    self.selected.truncate(s.selected_bytes);
                }
            } else {
                self.selected.extend_from_slice(bytes);
                if end {
                    s.selected_lines += 1;
                    s.selected_bytes = self.selected.len();
                }
            }
        }
        self.unfinished = !end;
        s.lines += u64::from(end);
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

const INVALID: i32 = 1;
const EXCEEDED: i32 = 2;
const IO_ERROR: i32 = 3;
const PANIC: i32 = 4;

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
    file: impl Read,
    offset: u64,
    limit: u64,
    display_limit: usize,
    artifact_limit: usize,
    complete: bool,
) -> io::Result<Snapshot> {
    if offset == 0 || limit == 0 || (complete && offset != 1) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let capacity = if complete {
        artifact_limit
    } else {
        display_limit
    };
    let mut output = Vec::new();
    let request = Request {
        handle: -1,
        offset,
        limit,
        display_limit,
        output: std::ptr::null_mut(),
        capacity,
        complete: u8::from(complete),
    };
    let summary = scan_into(file, &request, |offset, bytes| {
        if bytes.len() > capacity - offset {
            return Err(EXCEEDED);
        }
        output.try_reserve(bytes.len()).map_err(|_| IO_ERROR)?;
        output.extend_from_slice(bytes);
        Ok(())
    })
    .map_err(|code| match code {
        EXCEEDED => io::Error::from(io::ErrorKind::FileTooLarge),
        INVALID => io::Error::from(io::ErrorKind::InvalidInput),
        _ => io::Error::other("file scan failed"),
    })?;
    let (selected, full) = if complete {
        (output[..summary.selected_bytes].to_vec(), Some(output))
    } else {
        (output, None)
    };
    Ok(Snapshot {
        selected,
        full,
        total_lines: summary.lines,
        selected_lines: summary.selected_lines,
        source: summary.source,
        decoded: summary.decoded,
        byte_limited: summary.byte_limited != 0,
        oversized_first: summary.oversized_first != 0,
    })
}

fn scan(file: impl Read, request: &Request, output: &mut [u8]) -> Result<Summary, i32> {
    scan_into(file, request, |offset, bytes| {
        output
            .get_mut(offset..offset + bytes.len())
            .ok_or(if request.complete == 1 {
                EXCEEDED
            } else {
                INVALID
            })?
            .copy_from_slice(bytes);
        Ok(())
    })
}

fn scan_into(
    mut file: impl Read,
    request: &Request,
    mut append: impl FnMut(usize, &[u8]) -> Result<(), i32>,
) -> Result<Summary, i32> {
    let mut window = Window {
        request,
        summary: Summary::default(),
        selected: Vec::new(),
        unfinished: false,
    };
    let mut raw_hash = Sha256::new();
    let mut decoded_hash = None;
    let mut buffer = vec![0; 128 * 1024];
    let mut held = 0;
    let mut written = 0;
    loop {
        let n = match file.read(&mut buffer[held..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(|_| IO_ERROR)?,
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
        if request.complete == 1 {
            append(written, text.as_bytes())?;
            written += text.len();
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
    if request.complete == 0 {
        written = window.selected.len();
        append(0, &window.selected)?;
    }
    let mut summary = window.summary;
    summary.source = raw_hash.finalize().into();
    summary.decoded = decoded_hash.map_or(summary.source, |hash| hash.finalize().into());
    summary.written = written;
    Ok(summary)
}

#[cfg(unix)]
unsafe fn duplicate(handle: isize) -> io::Result<File> {
    use std::os::fd::BorrowedFd;
    let fd = i32::try_from(handle).map_err(|_| io::ErrorKind::InvalidInput)?;
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    borrowed.try_clone_to_owned().map(File::from)
}

#[cfg(windows)]
unsafe fn duplicate(handle: isize) -> io::Result<File> {
    use std::os::windows::io::BorrowedHandle;
    let borrowed = unsafe { BorrowedHandle::borrow_raw(handle as _) };
    borrowed.try_clone_to_owned().map(File::from)
}

#[no_mangle]
unsafe extern "C" fn variant1_read_file(request: *const Request, summary: *mut Summary) -> i32 {
    catch_unwind(|| {
        let Some(req) = (unsafe { request.as_ref() }) else {
            return INVALID;
        };
        if summary.is_null()
            || req.output.is_null()
            || req.capacity > isize::MAX as usize
            || req.handle < 0
            || req.offset == 0
            || req.limit == 0
            || req.complete > 1
            || (req.complete == 1 && req.offset != 1)
            || (req.complete == 0 && req.capacity < req.display_limit)
        {
            return INVALID;
        }
        let Ok(file) = (unsafe { duplicate(req.handle) }) else {
            return IO_ERROR;
        };
        let output = unsafe { std::slice::from_raw_parts_mut(req.output, req.capacity) };
        match scan(file, req, output) {
            Ok(value) => {
                unsafe { summary.write(value) };
                0
            }
            Err(code) => code,
        }
    })
    .unwrap_or(PANIC)
}

#[cfg(test)]
mod tests;
