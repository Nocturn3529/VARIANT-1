use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Color {
    #[default]
    Default,
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub hidden: bool,
    pub strike: bool,
}

impl Style {
    pub(super) fn blank(self) -> Self {
        Self {
            bg: self.bg,
            ..Self::default()
        }
    }

    pub(super) fn apply(&mut self, mut codes: &[u16]) {
        while let Some((&code, rest)) = codes.split_first() {
            codes = rest;
            match code {
                0 => *self = Self::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 | 21 => self.underline = true,
                7 => self.reverse = true,
                8 => self.hidden = true,
                9 => self.strike = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                23 => self.italic = false,
                24 => self.underline = false,
                27 => self.reverse = false,
                28 => self.hidden = false,
                29 => self.strike = false,
                30..=37 => self.fg = Color::Index((code - 30) as u8),
                39 => self.fg = Color::Default,
                40..=47 => self.bg = Color::Index((code - 40) as u8),
                49 => self.bg = Color::Default,
                90..=97 => self.fg = Color::Index((code - 90 + 8) as u8),
                100..=107 => self.bg = Color::Index((code - 100 + 8) as u8),
                38 | 48 | 58 => {
                    let color = match *codes {
                        [5, n, ref other @ ..] if n <= 255 => {
                            codes = other;
                            Color::Index(n as u8)
                        }
                        [2, r, g, b, ref other @ ..] if r.max(g).max(b) <= 255 => {
                            codes = other;
                            Color::Rgb(r as u8, g as u8, b as u8)
                        }
                        _ => break,
                    };
                    match code {
                        38 => self.fg = color,
                        48 => self.bg = color,
                        _ => (),
                    }
                }
                _ => (),
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Cell {
    pub ch: char,
    pub width: u8,
    pub style: Style,
    suffix: Option<Box<str>>,
}

impl Cell {
    fn space(style: Style) -> Self {
        Self {
            ch: ' ',
            width: 1,
            style,
            suffix: None,
        }
    }

    pub fn text(&self, out: &mut String) {
        if self.width == 0 {
            return;
        }
        if self.style.hidden {
            out.push_str(if self.width == 2 { "  " } else { " " });
        } else {
            out.push(self.ch);
            if let Some(extra) = &self.suffix {
                out.push_str(extra)
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Line {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
    pub blank: Style,
}

impl Line {
    pub(super) fn blank(style: Style) -> Self {
        Self {
            blank: style,
            ..Self::default()
        }
    }

    fn detach(&mut self, index: usize) {
        match self.cells.get(index).map(|c| c.width) {
            Some(0) if index > 0 => self.cells[index - 1] = Cell::space(Style::default()),
            Some(2) if index + 1 < self.cells.len() => {
                self.cells[index + 1] = Cell::space(Style::default())
            }
            _ => (),
        }
    }

    pub(super) fn erase(&mut self, start: usize, end: usize, style: Style) {
        if start >= end {
            return;
        }
        self.detach(start);
        self.detach(end - 1);
        if style.bg != self.blank.bg && self.cells.len() < end {
            self.cells.resize(end, Cell::space(self.blank));
        }
        let end = end.min(self.cells.len());
        if start < end {
            self.cells[start..end].fill(Cell::space(style));
        }
    }

    pub(super) fn truncate(&mut self, cols: usize) {
        self.cells.truncate(cols);
        if self.cells.last().is_some_and(|c| c.width == 2) {
            self.cells.pop();
        }
    }

    pub(super) fn shift(&mut self, at: usize, n: usize, cols: usize, insert: bool, style: Style) {
        let n = n.min(cols - at);
        if n == 0 {
            return;
        }
        if self.cells.get(at).is_some_and(|c| c.width == 0) {
            self.erase(at, at + 1, style);
        }
        if insert {
            self.cells.resize(cols, Cell::space(self.blank));
            self.cells[at..].rotate_right(n);
            self.cells[at..at + n].fill(Cell::space(style));
            self.truncate(cols);
        } else {
            self.erase(at, at + n, style);
            self.cells.resize(cols, Cell::space(self.blank));
            self.cells[at..].rotate_left(n);
            self.cells[cols - n..].fill(Cell::space(style));
        }
        self.wrapped = false;
    }

    pub(super) fn extend_previous(&mut self, end: usize, c: char) -> bool {
        let width = c.width().unwrap_or(0);
        if end == 0 || end > self.cells.len() {
            return width == 0;
        }
        let idx = if self.cells[end - 1].width == 0 {
            end.saturating_sub(2)
        } else {
            end - 1
        };
        let cell = &mut self.cells[idx];
        if width != 0
            && !cell
                .suffix
                .as_ref()
                .is_some_and(|s| s.ends_with('\u{200d}'))
        {
            return false;
        }
        let extra = cell.suffix.as_deref().unwrap_or_default();
        if extra.len() + c.len_utf8() > 32 {
            return width == 0;
        }
        cell.suffix = Some(format!("{extra}{c}").into_boxed_str());
        true
    }

    pub(super) fn put(&mut self, x: usize, c: char, width: usize, style: Style) {
        self.detach(x);
        if width == 2 {
            self.detach(x + 1);
        }
        if self.cells.len() < x + width {
            self.cells.resize(x + width, Cell::space(self.blank));
        }
        self.cells[x] = Cell {
            ch: c,
            style,
            width: width as u8,
            suffix: None,
        };
        if width == 2 {
            self.cells[x + 1] = Cell {
                width: 0,
                ..Cell::space(style)
            };
        }
    }
}
