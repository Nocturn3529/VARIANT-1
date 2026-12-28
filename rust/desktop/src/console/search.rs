use super::{Console, Output, Zeroizing};

const LIMIT: usize = 1000;
type Point = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub start: Point,
    pub end: Point,
}

#[derive(Default)]
struct Line {
    text: Zeroizing<String>,
    positions: Vec<(usize, Hit)>,
}

impl Line {
    fn push(&mut self, c: char, hit: Hit, exact: bool) {
        self.positions.push((self.text.len(), hit));
        if exact {
            self.text.push(c);
        } else {
            self.text.extend(c.to_lowercase());
        }
    }

    fn scan(&mut self, needle: &str, search: &mut Search) {
        let word = |c: char| c == '_' || c.is_alphanumeric();
        let at = |byte| self.positions[self.positions.partition_point(|(i, _)| *i <= byte) - 1].1;
        for (byte, _) in self.text.match_indices(needle) {
            let end = byte + needle.len();
            if search.word
                && (self.text[..byte].chars().next_back().is_some_and(word)
                    || self.text[end..].chars().next().is_some_and(word))
            {
                continue;
            }
            let start = at(byte).start;
            let end = at(end - 1).end;
            if search.hits.last().is_some_and(|last| last.end >= start) {
                continue;
            }
            search.hits.push(Hit { start, end });
            if search.hits.len() == LIMIT * 2 {
                search.hits.drain(..LIMIT);
                search.clipped = true;
            }
        }
        self.text.clear();
        self.positions.clear();
    }
}

#[derive(PartialEq, Eq)]
struct Stamp {
    cursor: u64,
    bytes: usize,
    grid: Option<(usize, usize, u64, bool)>,
}

#[derive(Default)]
pub(crate) struct Search {
    pub query: Zeroizing<String>,
    pub exact: bool,
    pub word: bool,
    pub focus: bool,
    pub clipped: bool,
    pub hits: Vec<Hit>,
    pub current: usize,
    jump: bool,
    stamp: Option<Stamp>,
}

impl Search {
    pub fn refresh(&mut self, output: &Output, changed: bool) {
        let stamp = Stamp {
            cursor: output.cursor,
            bytes: output.text.len(),
            grid: output
                .screen
                .as_ref()
                .map(|s| (s.columns(), s.rows(), s.discarded, s.alternate_screen())),
        };
        if !changed && self.stamp.as_ref() == Some(&stamp) {
            return;
        }
        let selected = self.hits.get(self.current).copied();
        let moved = self
            .stamp
            .as_ref()
            .and_then(|s| s.grid)
            .zip(stamp.grid)
            .is_some_and(|(a, b)| a.2 != b.2 || a.3 != b.3);
        self.stamp = Some(stamp);
        self.hits.clear();
        self.clipped = false;
        self.current = 0;
        self.jump = false;
        if self.query.is_empty() || self.query.chars().any(char::is_control) {
            return;
        }
        let needle = if self.exact {
            self.query.clone()
        } else {
            Zeroizing::new(self.query.to_lowercase())
        };
        let mut line = Line::default();
        if let Some(screen) = &output.screen {
            let mut glyph = String::new();
            for y in 0..screen.rows() {
                let Some(row) = screen.line(y) else { break };
                for (x, cell) in row.cells.iter().take(screen.columns()).enumerate() {
                    if cell.width == 0 {
                        continue;
                    }
                    let hit = Hit {
                        start: (y, x),
                        end: (y, x + usize::from(cell.width) - 1),
                    };
                    glyph.clear();
                    cell.text(&mut glyph);
                    for c in glyph.chars() {
                        line.push(c, hit, self.exact);
                    }
                }
                if !row.wrapped {
                    line.scan(&needle, self);
                }
            }
        } else {
            for (i, c) in output.text.char_indices() {
                if c == '\n' {
                    line.scan(&needle, self);
                } else {
                    line.push(
                        c,
                        Hit {
                            start: (0, i),
                            end: (0, i + c.len_utf8() - 1),
                        },
                        self.exact,
                    );
                }
            }
        }
        line.scan(&needle, self);
        if self.hits.len() > LIMIT {
            self.hits.drain(..self.hits.len() - LIMIT);
            self.clipped = true;
        }
        self.current = selected
            .filter(|_| !changed && !moved)
            .and_then(|hit| self.hits.iter().position(|h| *h == hit))
            .unwrap_or_else(|| self.hits.len().saturating_sub(1));
        self.jump = changed && !self.hits.is_empty();
    }

    pub fn step(&mut self, previous: bool) {
        let count = self.hits.len();
        if count > 0 {
            self.current = (self.current + if previous { count - 1 } else { 1 }) % count;
            self.jump = true;
        }
    }

    pub fn take_jump(&mut self) -> Option<Point> {
        if !std::mem::take(&mut self.jump) {
            return None;
        }
        self.hits.get(self.current).map(|h| h.start)
    }

    pub fn highlight(&self, point: Point) -> Option<bool> {
        let i = self.hits.partition_point(|hit| hit.end < point);
        (self.hits.get(i)?.start <= point).then_some(i == self.current)
    }
}

impl Console {
    pub(crate) fn open_search(&mut self) {
        if self.picking_split
            || self.selected().is_none()
            || !self.ready()
            || self.confirming()
            || self.direct.pending()
        {
            return;
        }
        self.direct.reset();
        self.output.plain_selection = None;
        self.output.search.get_or_insert_default().focus = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{Dimensions, screen::Screen};

    fn query(text: &str) -> Search {
        Search {
            query: Zeroizing::new(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn plain_output_matches_unicode_in_byte_ranges_and_cycles_in_both_directions() {
        let mut output = Output::default();
        output.text = "Échec error_error\nERROR • error • ÉCHEC".into();
        let mut find = query("échec");
        find.refresh(&output, true);
        assert_eq!(find.hits.len(), 2);
        let last = find.take_jump().unwrap();
        assert_eq!(find.highlight(last), Some(true));
        find.step(false);
        assert_eq!(find.take_jump(), Some((0, 0)));
        find.step(false);
        assert_eq!(find.take_jump(), Some(last));
        find.step(false);
        find.step(true);
        assert_eq!(find.take_jump(), Some(last));
        find.query = Zeroizing::new("error".into());
        find.word = true;
        find.refresh(&output, true);
        assert_eq!(find.hits.len(), 2);
        find.exact = true;
        find.refresh(&output, true);
        let hit = find.hits[0];
        assert_eq!(find.hits.len(), 1);
        assert_eq!(&output.text[hit.start.1..=hit.end.1], "error");
    }

    #[test]
    fn grid_maps_wrapped_wide_and_combining_text_and_never_indexes_hidden_output() {
        let mut output = Output::default();
        let mut grid = Screen::new(Dimensions { cols: 6, rows: 3 });
        grid.feed("test東京e\u{301}\r\n\x1b[8msecret\x1b[0m");
        output.screen = Some(grid);
        let mut find = query("東京e\u{301}");
        find.refresh(&output, true);
        assert_eq!(
            find.hits,
            [Hit {
                start: (0, 4),
                end: (1, 2)
            }]
        );
        assert_eq!(find.highlight((1, 1)), Some(true));
        assert_eq!(find.highlight((1, 3)), None);
        find.query = Zeroizing::new("secret".to_owned());
        find.refresh(&output, true);
        assert!(find.hits.is_empty());
        find.query = Zeroizing::new("test".into());
        output.screen.as_mut().unwrap().feed("\x1b[?1049h");
        find.refresh(&output, true);
        assert!(find.hits.is_empty());
        output.screen.as_mut().unwrap().feed("\x1b[?1049l");
        find.refresh(&output, false);
        assert_eq!(find.hits.len(), 1);
    }

    #[test]
    fn retain_recent_matches_without_stealing_scroll_on_incoming_output() {
        let mut output = Output::default();
        output.text = "x".repeat(3022);
        let mut find = query("x");
        find.refresh(&output, true);
        assert_eq!(find.hits.len(), LIMIT);
        assert!(find.clipped);
        assert_eq!(find.take_jump(), Some((0, 3021)));
        output.text.push('x');
        find.refresh(&output, false);
        assert!(find.take_jump().is_none());
        assert_eq!(find.hits[find.current].start, (0, 3021));
        output.text.clear();
        find.refresh(&output, false);
        assert!(find.hits.is_empty());
    }
}
