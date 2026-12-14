use std::io::{Error, Result};

pub(super) const LIMIT: usize = 512 * 1024;
#[cfg(not(windows))]
const BREAKS: [&str; 3] = ["\n", "\r\n", "\r"];

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Text {
    pub body: String,
    bom: bool,
    breaks: Vec<u8>,
}

impl Text {
    pub fn decode(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() > LIMIT {
            return Err(Error::other("Open a text file no larger than 512 KiB."));
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::other("Open a UTF-8 text file."))?;
        let bom = text.starts_with('\u{feff}');
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut body = String::with_capacity(text.len());
        let mut breaks = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' | '\n' => {
                    body.push('\n');
                    breaks.push(if c == '\n' {
                        0
                    } else if chars.next_if_eq(&'\n').is_some() {
                        1
                    } else {
                        2
                    });
                }
                '\t' => body.push(c),
                c if c.is_ascii_control() => {
                    return Err(Error::other(
                        "Choose a UTF-8 text file without binary data.",
                    ));
                }
                c => body.push(c),
            }
        }
        Ok(Self { body, bom, breaks })
    }

    #[cfg(not(windows))]
    pub fn encode(&self, draft: &str) -> Result<Vec<u8>> {
        if draft.len() > LIMIT {
            return Err(Error::other("The file exceeds 512 KiB."));
        }
        let normalized = Self::decode(draft.as_bytes().to_vec())?;
        let mut encoded = String::with_capacity(draft.len());
        if self.bom || normalized.bom {
            encoded.push('\u{feff}');
        }
        let mut counts = [0usize; 3];
        for &kind in &self.breaks {
            counts[kind as usize] += 1;
        }
        let common = self
            .breaks
            .iter()
            .copied()
            .find(|&k| counts[k as usize] == *counts.iter().max().unwrap())
            .unwrap_or_default();
        let suffix = self
            .body
            .rsplit('\n')
            .zip(normalized.body.rsplit('\n'))
            .take_while(|(a, b)| a == b)
            .count();
        let old = self.breaks.len() + 1 - suffix;
        let new = normalized.breaks.len() + 1 - suffix;
        for (index, line) in normalized.body.split('\n').enumerate() {
            encoded.push_str(line);
            if index < normalized.breaks.len() {
                let end = if index >= new {
                    self.breaks[old + (index - new)]
                } else if index < old {
                    self.breaks.get(index).copied().unwrap_or(common)
                } else {
                    common
                };
                encoded.push_str(BREAKS[end as usize]);
            }
        }
        if encoded.len() > LIMIT {
            return Err(Error::other("The file exceeds 512 KiB on disk."));
        }
        Ok(encoded.into_bytes())
    }
}
