use super::screen::Screen;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

pub(super) const PAGE: u64 = 64 * 1024;
pub(super) const FRAMES: usize = 500;
const KEEP: usize = 192 * 1024;

#[derive(Default)]
enum Escape {
    #[default]
    None,
    Start,
    Csi,
    String,
    End,
    Charset,
}

#[derive(Default)]
struct Decoder {
    escape: Escape,
    carry: Vec<u8>,
    carriage: bool,
}

impl Decoder {
    fn push(&mut self, text: &mut String, data: &[u8], mut screen: Option<&mut Screen>) {
        let mut input = std::mem::take(&mut self.carry);
        input.extend_from_slice(data);
        let mut bytes = input.as_slice();
        while !bytes.is_empty() {
            match std::str::from_utf8(bytes) {
                Ok(s) => {
                    self.print(text, s, screen.as_deref_mut());
                    break;
                }
                Err(e) => {
                    let (valid, rest) = bytes.split_at(e.valid_up_to());
                    self.print(
                        text,
                        std::str::from_utf8(valid).unwrap(),
                        screen.as_deref_mut(),
                    );
                    if let Some(n) = e.error_len() {
                        self.print(text, "�", screen.as_deref_mut());
                        bytes = &rest[n..];
                    } else {
                        self.carry.extend_from_slice(rest);
                        break;
                    }
                }
            }
        }
    }

    fn print(&mut self, text: &mut String, s: &str, screen: Option<&mut Screen>) {
        use Escape::*;
        if let Some(screen) = screen {
            screen.feed(s);
        }
        for c in s.chars() {
            self.escape = match (&self.escape, c) {
                (String | End, '\x07' | '\u{9c}') | (End, '\\') => None,
                (String | End, '\x1b') => End,
                (String | End, _) => String,
                (_, '\x1b') => Start,
                (Start, '[') | (_, '\u{9b}') => Csi,
                (Start, ']' | 'P' | '^' | '_' | 'X')
                | (_, '\u{90}' | '\u{98}' | '\u{9d}'..='\u{9f}') => String,
                (Start, '(' | ')' | '*' | '+' | '#' | '%') => Charset,
                (Start | Charset, _) => None,
                (Csi, '@'..='~') => None,
                (Csi, _) => Csi,
                (None, '\r') => {
                    self.carriage = true;
                    None
                }
                (None, '\n') => {
                    self.carriage = false;
                    text.push('\n');
                    None
                }
                (None, '\x08') => {
                    if !text.ends_with('\n') {
                        text.pop();
                    }
                    None
                }
                (None, c) => {
                    if c == '\t'
                        || (!c.is_control()
                            && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
                    {
                        if std::mem::take(&mut self.carriage) {
                            text.truncate(text.rfind('\n').map_or(0, |n| n + 1));
                        }
                        text.push(c);
                    }
                    None
                }
            };
        }
    }
}

#[derive(Default)]
pub struct Output {
    pub cursor: u64,
    pub clipped: bool,
    pub text: String,
    pub screen: Option<Screen>,
    pub(crate) plain_selection: Option<std::ops::Range<usize>>,
    pub(crate) search: Option<super::search::Search>,
    pub(crate) jump_bottom: bool,
    streams: [Decoder; 3],
}

impl Output {
    pub(super) fn tail(end: u64) -> Self {
        let cursor = end.saturating_sub(PAGE);
        Self {
            cursor,
            clipped: cursor > 0,
            ..Self::default()
        }
    }

    pub(super) fn append(&mut self, result: &Value, kind: &str, id: &str) -> Option<u64> {
        let next = result["next_cursor"].as_u64()?;
        let end = result["end_cursor"].as_u64()?;
        let frames = result["frames"].as_array()?;
        if result["schema"] != "variant1.execution-output-page.v1"
            || result["entity"]["kind"] != kind
            || result["entity"]["id"] != id
            || result["after_cursor"] != self.cursor
            || frames.len() > FRAMES
            || next > end
            || next.checked_sub(self.cursor)? > PAGE
            || result["more"] != (next < end)
            || (next == self.cursor && next < end)
        {
            return None;
        }
        let mut cursor = self.cursor;
        let mut data = Vec::with_capacity(frames.len());
        for frame in frames {
            let stream = match frame["stream"].as_str()? {
                "terminal" => 0,
                "stdout" => 1,
                "stderr" => 2,
                _ => return None,
            };
            let to = frame["end_cursor"].as_u64()?;
            let count: usize = to.checked_sub(cursor)?.try_into().ok()?;
            let encoded = frame["data_base64"].as_str()?;
            if frame["start_cursor"] != cursor
                || to > next
                || count == 0
                || frame["bytes"] != count
                || encoded.len() != count.div_ceil(3) * 4
            {
                return None;
            }
            let raw = STANDARD.decode(encoded).ok()?;
            if raw.len() != count {
                return None;
            }
            data.push((stream, raw));
            cursor = to;
        }
        if next != cursor {
            return None;
        }
        for (stream, raw) in data {
            self.streams[stream].push(
                &mut self.text,
                &raw,
                self.screen.as_mut().filter(|_| stream == 0),
            );
        }
        if self.text.len() > KEEP {
            let at = self.text.ceil_char_boundary(self.text.len() - KEEP);
            self.text.drain(..at);
            self.clipped = true;
        }
        self.cursor = cursor;
        Some(end)
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
