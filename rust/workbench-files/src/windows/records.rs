use super::{names::safe, Entry, Node, ROW_LIMIT};
use std::io::{Error, ErrorKind, Result};

const NEXT: usize = 0;
const ATTRIBUTES: usize = 56;
const NAME_LEN: usize = 60;
const TAG: usize = 68;
const ID: usize = 72;
const NAME: usize = 88;
const DIRECTORY: u32 = 0x10;
const HIDDEN_TYPES: u32 = 0x40 | 0x400 | 0x1000 | 0x40000 | 0x400000;

#[cfg(windows)]
const _: () = {
    use std::mem::offset_of;
    use windows_sys::Win32::Storage::FileSystem::*;
    assert!(NEXT == offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset));
    assert!(ATTRIBUTES == offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes));
    assert!(NAME_LEN == offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength));
    assert!(TAG == offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag));
    assert!(ID == offset_of!(FILE_ID_EXTD_DIR_INFO, FileId));
    assert!(NAME == offset_of!(FILE_ID_EXTD_DIR_INFO, FileName));
    assert!(DIRECTORY == FILE_ATTRIBUTE_DIRECTORY);
    assert!(
        HIDDEN_TYPES
            == FILE_ATTRIBUTE_DEVICE
                | FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    );
};

pub(super) fn allowed(attributes: u32, directory: bool) -> bool {
    (attributes & DIRECTORY != 0) == directory && attributes & HIDDEN_TYPES == 0
}

fn invalid() -> Error {
    Error::new(
        ErrorKind::InvalidData,
        "The folder listing could not be verified.",
    )
}

fn number(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(at..at + 4)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?,
    ))
}

#[derive(Default)]
pub(super) struct Page {
    pub entries: Vec<Entry>,
    pub omitted: bool,
    seen: usize,
}

impl Page {
    pub fn append(&mut self, volume: u64, mut data: &[u8]) -> Result<bool> {
        loop {
            let next = number(data, NEXT)? as usize;
            let row = if next == 0 {
                data
            } else {
                if !next.is_multiple_of(8) || next >= data.len() {
                    return Err(invalid());
                }
                &data[..next]
            };
            let length = number(row, NAME_LEN)? as usize;
            if length == 0 || !length.is_multiple_of(2) || length > 510 {
                return Err(invalid());
            }
            let raw = row.get(NAME..NAME + length).ok_or_else(invalid)?;
            let text = String::from_utf16(
                &raw.as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect::<Vec<_>>(),
            );
            let attr = number(row, ATTRIBUTES)?;
            let folder = attr & DIRECTORY != 0;
            let id: [u8; 16] = row[ID..NAME].try_into().map_err(|_| invalid())?;
            if !matches!(text.as_deref(), Ok(".") | Ok("..")) {
                self.seen += 1;
                if self.seen > ROW_LIMIT {
                    self.omitted = true;
                    return Ok(false);
                }
                if let Some(name) = text.ok().filter(|n| {
                    safe(n)
                        && allowed(attr, folder)
                        && id != [0; 16]
                        && matches!(number(row, TAG), Ok(0))
                }) {
                    self.entries.push(Entry {
                        name,
                        folder,
                        node: Node { volume, id },
                    });
                } else {
                    self.omitted = true;
                }
            }
            if next == 0 {
                return Ok(true);
            }
            data = &data[next..];
        }
    }
}
