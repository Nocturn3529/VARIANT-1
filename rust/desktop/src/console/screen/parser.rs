use super::{Cursor, Dimensions, Screen};

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Charset(usize),
    Intermediate,
    String,
    End,
    Csi,
    Ignore,
}

#[derive(Default)]
pub(super) struct Parser {
    state: State,
    args: String,
}

impl Screen {
    pub(in crate::console) fn feed(&mut self, text: &str) {
        use State::*;
        for c in text.chars() {
            let old = std::mem::take(&mut self.parser.state);
            self.parser.state = match (old, c) {
                (_, '\x18' | '\x1a') => Ground,
                (String | End, '\x07' | '\u{9c}') | (End, '\\') => Ground,
                (String | End, '\x1b') => End,
                (String | End, _) => String,
                (_, '\x1b') => Escape,
                (Escape, ']' | 'P' | 'X' | '^' | '_')
                | (_, '\u{90}' | '\u{98}' | '\u{9d}'..='\u{9f}') => String,
                (Escape, '[') | (_, '\u{9b}') => {
                    self.parser.args.clear();
                    Csi
                }
                (Escape, '(') => Charset(0),
                (Escape, ')') => Charset(1),
                (Charset(i), _) => {
                    self.page.cursor.graphics[i] = c == '0';
                    Ground
                }
                (Escape | Intermediate, ' '..='/') => Intermediate,
                (Intermediate, _) => Ground,
                (Escape, _) => {
                    self.escape(c);
                    Ground
                }
                (Csi, '@'..='~') => {
                    let mut args = std::mem::take(&mut self.parser.args);
                    self.csi(&args, c);
                    args.clear();
                    self.parser.args = args;
                    Ground
                }
                (Csi, ' '..='?') if self.parser.args.len() < 128 => {
                    self.parser.args.push(c);
                    Csi
                }
                (Ignore, '@'..='~') => Ground,
                (Ignore | Csi, _) => Ignore,
                (Ground, _) => {
                    let Cursor { x, y, .. } = self.page.cursor;
                    match c {
                        '\r' => self.move_to(0, y),
                        '\n' | '\x0b' | '\x0c' | '\u{84}' => {
                            if self.newline {
                                self.move_to(0, y);
                            }
                            self.index(true);
                        }
                        '\x08' => self.move_to(x.saturating_sub(1), y),
                        '\t' => self.move_to((x / 8 + 1) * 8, y),
                        '\x0e' => self.page.cursor.bank = 1,
                        '\x0f' => self.page.cursor.bank = 0,
                        '\u{85}' => self.escape('E'),
                        '\u{8d}' => self.index(false),
                        _ => self.print(c),
                    }
                    Ground
                }
            }
        }
    }

    fn escape(&mut self, c: char) {
        match c {
            '7' => self.page.saved = self.page.cursor,
            '8' => self.page.cursor = self.page.saved,
            'D' => self.index(true),
            'E' => {
                self.page.cursor.x = 0;
                self.index(true)
            }
            'M' => self.index(false),
            'c' => {
                *self = Self::new(Dimensions {
                    cols: self.cols as u16,
                    rows: self.rows as u16,
                })
            }
            _ => (),
        }
    }

    fn mode(&mut self, private: bool, code: u16, enabled: bool) {
        match (private, code) {
            (true, 1) => self.application = enabled,
            (true, 5) => self.reverse = enabled,
            (true, 6) => {
                self.page.cursor.origin = enabled;
                self.position(0, 0);
            }
            (true, 7) => {
                self.wrap = enabled;
                self.page.cursor.pending_wrap = false
            }
            (true, 25) => self.shown = enabled,
            (true, 47 | 1047 | 1049) => self.alternate(enabled),
            (true, 1048) => self.escape(if enabled { '7' } else { '8' }),
            (true, 2004) => self.bracketed = enabled,
            (false, 4) => self.insert = enabled,
            (false, 20) => self.newline = enabled,
            _ => (),
        }
    }

    fn csi(&mut self, raw: &str, c: char) {
        let private = raw.starts_with('?');
        let body = raw.strip_prefix('?').unwrap_or(raw);
        if c == 'q'
            && let Some(shape) = body.strip_suffix(' ')
        {
            self.shape = shape.parse::<u16>().ok().filter(|n| *n <= 6).unwrap_or(0);
            return;
        }
        let mut codes = [0; 32];
        let mut count = 0;
        let mut sep = 0;
        for (i, field) in body.split([';', ':']).enumerate() {
            if i >= codes.len() {
                return;
            }
            let part = if field.is_empty() {
                0
            } else if let Ok(n) = field.parse::<u16>() {
                n
            } else {
                return;
            };
            let is_space = c == 'm'
                && field.is_empty()
                && sep > 0
                && body.as_bytes()[sep - 1] == b':'
                && count >= 2
                && codes[count - 1] == 2
                && matches!(codes[count - 2], 38 | 48 | 58);
            sep += field.len() + 1;
            if !is_space {
                codes[count] = part;
                count += 1;
            }
        }
        let args = &codes[..count];
        if c == 'h' || c == 'l' {
            for &arg in args {
                self.mode(private, arg, c == 'h')
            }
            return;
        }
        if private {
            return;
        }
        let first = codes[0];
        let n = usize::from(first.max(1));
        let second = usize::from(codes[1]);
        let Cursor { x, y, style, .. } = self.page.cursor;
        let (top, bottom) = (self.page.top, self.page.bottom);
        let blank = style.blank();
        match c {
            'A' | 'F' => self.move_to(
                if c == 'F' { 0 } else { x },
                y.saturating_sub(n).max(if y >= top { top } else { 0 }),
            ),
            'B' | 'E' | 'e' => self.move_to(
                if c == 'E' { 0 } else { x },
                if y <= bottom {
                    (y + n).min(bottom)
                } else {
                    y + n
                },
            ),
            'C' | 'a' => self.move_to(x + n, y),
            'D' => self.move_to(x.saturating_sub(n), y),
            'G' | '\x60' => self.move_to(n - 1, y),
            'd' => self.position(x, n - 1),
            'H' | 'f' => self.position(second.saturating_sub(1), n - 1),
            'I' => self.move_to((x / 8 + n) * 8, y),
            'Z' => self.move_to(x.div_ceil(8).saturating_sub(n) * 8, y),
            'J' => self.erase_display(first),
            'K' => {
                let row = &mut self.page.lines[y];
                match first {
                    0 => row.erase(x, self.cols, blank),
                    1 => row.erase(0, x + 1, blank),
                    2 => row.erase(0, self.cols, blank),
                    _ => return,
                }
                if first != 1 {
                    row.wrapped = false
                }
            }
            'X' => self.page.lines[y].erase(x, (x + n).min(self.cols), blank),
            '@' | 'P' => self.page.lines[y].shift(x, n, self.cols, c == '@', blank),
            'L' | 'M' if (top..=bottom).contains(&y) => {
                self.scroll(y, bottom, c == 'M', n);
                self.move_to(0, y);
            }
            'S' | 'T' => self.scroll(top, bottom, c == 'S', n),
            'r' => {
                let end = if second == 0 { self.rows } else { second };
                if n < end && end <= self.rows {
                    self.page.top = n - 1;
                    self.page.bottom = end - 1;
                    self.position(0, 0);
                }
            }
            'm' => self.page.cursor.style.apply(args),
            's' => self.escape('7'),
            'u' => self.escape('8'),
            'b' => {
                if let Some(last) = self.last {
                    for _ in 0..n.min(self.cols) {
                        self.print(last)
                    }
                }
            }
            _ => (),
        }
    }
}
