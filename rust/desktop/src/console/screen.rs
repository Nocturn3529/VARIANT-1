mod cells;
mod parser;

use super::Dimensions;
pub(crate) use cells::{Color, Line, Style};
use parser::Parser;
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Default)]
struct Cursor {
    x: usize,
    y: usize,
    pending_wrap: bool,
    style: Style,
    origin: bool,
    graphics: [bool; 2],
    bank: usize,
}

struct Page {
    lines: VecDeque<Line>,
    cursor: Cursor,
    saved: Cursor,
    top: usize,
    bottom: usize,
}

impl Page {
    fn new(rows: usize) -> Self {
        Self {
            lines: vec![Line::default(); rows].into(),
            cursor: Cursor::default(),
            saved: Cursor::default(),
            top: 0,
            bottom: rows - 1,
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        let discard = (self.cursor.y + 1).saturating_sub(rows);
        self.lines.drain(..discard);
        self.lines.resize_with(rows, Line::default);
        for line in &mut self.lines {
            line.truncate(cols);
        }
        for cursor in [&mut self.cursor, &mut self.saved] {
            cursor.x = cursor.x.min(cols - 1);
            cursor.y = cursor.y.saturating_sub(discard).min(rows - 1);
            cursor.pending_wrap = false;
        }
        self.top = 0;
        self.bottom = rows - 1;
    }
}

pub(crate) struct Screen {
    cols: usize,
    rows: usize,
    page: Page,
    primary: Option<Page>,
    history: VecDeque<Line>,
    parser: Parser,
    wrap: bool,
    insert: bool,
    newline: bool,
    shown: bool,
    last: Option<char>,
    pub application: bool,
    pub bracketed: bool,
    pub shape: u16,
    pub reverse: bool,
    pub discarded: u64,
}

impl Screen {
    pub(super) fn new(size: Dimensions) -> Self {
        let cols = usize::from(size.cols);
        let rows = usize::from(size.rows);
        Self {
            cols,
            rows,
            page: Page::new(rows),
            primary: None,
            history: VecDeque::new(),
            parser: Parser::default(),
            wrap: true,
            insert: false,
            newline: false,
            shown: true,
            last: None,
            application: false,
            bracketed: false,
            shape: 0,
            reverse: false,
            discarded: 0,
        }
    }

    pub(super) fn resize(&mut self, size: Dimensions) {
        let cols = usize::from(size.cols);
        let rows = usize::from(size.rows);
        if (self.cols, self.rows) == (cols, rows) {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.page.resize(cols, rows);
        if let Some(main) = &mut self.primary {
            main.resize(cols, rows);
        }
        self.trim();
    }

    fn alternate(&mut self, enabled: bool) {
        if enabled && self.primary.is_none() {
            self.primary = Some(std::mem::replace(&mut self.page, Page::new(self.rows)));
        } else if !enabled && let Some(main) = self.primary.take() {
            self.page = main;
        }
    }

    pub fn alternate_screen(&self) -> bool {
        self.primary.is_some()
    }

    pub(super) fn clear_scrollback(&mut self) {
        self.history.clear();
        self.discarded = 0;
    }

    pub(super) fn tail(&self, limit: usize) -> String {
        let mut lines = Vec::new();
        let mut count = 0;
        let rows = self.rows();
        for y in (0..rows).rev() {
            let Some(line) = self.line(y) else { break };
            let mut text = String::new();
            for cell in line.cells.iter().take(self.cols) {
                cell.text(&mut text);
            }
            if lines.is_empty() || !line.wrapped {
                text.truncate(text.trim_end_matches(' ').len());
            }
            if lines.is_empty() && text.is_empty() {
                continue;
            }
            if !lines.is_empty() && !line.wrapped {
                text.push('\n');
            }
            count += text.chars().count();
            lines.push(text);
            if count >= limit {
                break;
            }
        }
        lines.into_iter().rev().collect()
    }

    fn history_len(&self) -> usize {
        if self.alternate_screen() {
            0
        } else {
            self.history.len()
        }
    }

    pub fn line(&self, row: usize) -> Option<&Line> {
        let offset = self.history_len();
        if row < offset {
            self.history.get(row)
        } else {
            self.page.lines.get(row - offset)
        }
    }

    pub fn columns(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        if self.alternate_screen() {
            return self.rows;
        }
        let used = self
            .page
            .lines
            .iter()
            .rposition(|line| !line.cells.is_empty())
            .unwrap_or(0);
        self.history_len() + used.max(self.page.cursor.y) + 1
    }

    pub fn cursor(&self) -> Option<(usize, usize)> {
        self.shown
            .then_some((self.page.cursor.x, self.history_len() + self.page.cursor.y))
    }

    fn trim(&mut self) {
        let limit = (192 * 1024 / self.cols).min(2048);
        while self.history.len() > limit {
            self.history.pop_front();
            self.discarded += 1;
        }
    }

    fn scroll(&mut self, top: usize, bottom: usize, up: bool, n: usize) {
        let remember = up && top == 0 && bottom == self.rows - 1 && !self.alternate_screen();
        let blank = Line::blank(self.page.cursor.style.blank());
        for _ in 0..n.min(bottom - top + 1) {
            let (from, to) = if up { (top, bottom) } else { (bottom, top) };
            let removed = self.page.lines.remove(from).unwrap();
            if remember {
                self.history.push_back(removed);
            }
            self.page.lines.insert(to, blank.clone());
        }
        self.trim();
    }

    fn index(&mut self, forward: bool) {
        self.page.cursor.pending_wrap = false;
        let y = self.page.cursor.y;
        if y == if forward {
            self.page.bottom
        } else {
            self.page.top
        } {
            self.scroll(self.page.top, self.page.bottom, forward, 1);
        } else {
            self.page.cursor.y = if forward {
                (y + 1).min(self.rows - 1)
            } else {
                y.saturating_sub(1)
            };
        }
    }

    fn move_to(&mut self, x: usize, y: usize) {
        let cursor = &mut self.page.cursor;
        cursor.pending_wrap = false;
        cursor.x = x.min(self.cols - 1);
        cursor.y = if cursor.origin {
            y.clamp(self.page.top, self.page.bottom)
        } else {
            y.min(self.rows - 1)
        };
    }

    fn position(&mut self, x: usize, y: usize) {
        self.move_to(
            x,
            y + if self.page.cursor.origin {
                self.page.top
            } else {
                0
            },
        );
    }

    fn erase_display(&mut self, mode: u16) {
        let Cursor { x, y, style, .. } = self.page.cursor;
        let bg = style.blank();
        let range = match mode {
            0 => {
                self.page.lines[y].erase(x, self.cols, bg);
                y + 1..self.rows
            }
            1 => {
                self.page.lines[y].erase(0, x + 1, bg);
                0..y
            }
            2 => 0..self.rows,
            3 if !self.alternate_screen() => {
                self.discarded += self.history.len() as u64;
                self.history.clear();
                return;
            }
            _ => return,
        };
        for row in range {
            self.page.lines[row] = Line::blank(bg);
        }
    }

    fn print(&mut self, mut c: char) {
        if c.is_control()
            || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            return;
        }
        let Cursor {
            x,
            y,
            pending_wrap,
            style,
            graphics,
            bank,
            ..
        } = self.page.cursor;
        if graphics[bank] && ('\x60'..='~').contains(&c) {
            c = "◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·"
                .chars()
                .nth(c as usize - 96)
                .unwrap_or(c);
        }
        if self.page.lines[y].extend_previous(x + usize::from(pending_wrap), c) {
            return;
        }
        let width = c.width().unwrap_or(1).clamp(1, 2);
        if pending_wrap || x + width > self.cols {
            if self.wrap {
                self.page.lines[y].wrapped = true;
                self.index(true);
                self.page.cursor.x = 0;
            } else if x + width > self.cols {
                return;
            }
        }
        let cur = &mut self.page.cursor;
        let row = &mut self.page.lines[cur.y];
        if self.insert {
            row.shift(cur.x, width, self.cols, true, style.blank());
        }
        row.put(cur.x, c, width, style);
        cur.pending_wrap = cur.x + width >= self.cols && self.wrap;
        cur.x = (cur.x + width).min(self.cols - 1);
        self.last = Some(c);
    }

    pub fn selection(&self, a: (usize, usize), b: (usize, usize)) -> String {
        let ((top, start), (bottom, end)) = if a <= b { (a, b) } else { (b, a) };
        let mut out = String::new();
        for row in top..=bottom.min(self.rows() - 1) {
            let Some(line) = self.line(row) else { break };
            let mut from = if row == top { start } else { 0 };
            if line.cells.get(from).is_some_and(|c| c.width == 0) {
                from = from.saturating_sub(1);
            }
            let until = if row == bottom {
                end.saturating_add(1)
            } else {
                self.cols
            };
            for cell in line.cells.iter().take(until).skip(from) {
                cell.text(&mut out);
                if out.len() > 1024 * 1024 {
                    return String::new();
                }
            }
            if row != bottom && !line.wrapped {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
