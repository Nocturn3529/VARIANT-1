use super::*;

// Keep only source positions. Every jump, approval and copy continues to use the
// original Git patch, regardless of which rows we fold or draw next to each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Row {
    Header(usize),
    Inline(usize, Option<usize>),
    Split(Option<usize>, Option<usize>),
}

pub(super) struct Plan {
    pub rows: Vec<Row>,
    pub hunks: Vec<(usize, usize)>,
    pub column: f32,
    pub split: bool,
}

impl Plan {
    pub(super) fn new(
        lines: &[String],
        numbers: &[[Option<u32>; 2]],
        closed: &HashSet<usize>,
        split: bool,
    ) -> Self {
        let mut rows = Vec::with_capacity(lines.len());
        let mut hunks = Vec::new();
        let mut open = true;
        let mut i = 0;
        while let Some(line) = lines.get(i) {
            if line.starts_with("@@ ") {
                hunks.push((i, rows.len()));
                rows.push(Row::Header(i));
                open = !closed.contains(&i);
            } else if line.starts_with("Commit ") {
                open = true;
                rows.push(Row::Inline(i, None));
            } else if open {
                // Git emits removals before additions. Pair only within one
                // uninterrupted edit block, so no alignment can cross a hunk,
                // a commit heading or a missing-newline marker.
                if matches!(numbers[i], [Some(_), None] | [None, Some(_)]) {
                    let start = i;
                    while matches!(numbers.get(i), Some([Some(_), None])) {
                        i += 1;
                    }
                    let middle = i;
                    while matches!(numbers.get(i), Some([None, Some(_)])) {
                        i += 1;
                    }
                    let removed = middle - start;
                    let added = i - middle;
                    if split {
                        for n in 0..removed.max(added) {
                            rows.push(Row::Split(
                                (n < removed).then_some(start + n),
                                (n < added).then_some(middle + n),
                            ));
                        }
                    } else {
                        for n in 0..removed {
                            rows.push(Row::Inline(start + n, (n < added).then_some(middle + n)));
                        }
                        for n in 0..added {
                            rows.push(Row::Inline(middle + n, (n < removed).then_some(start + n)));
                        }
                    }
                    continue;
                }
                if split && numbers[i][0].is_some() {
                    rows.push(Row::Split(Some(i), Some(i)));
                } else {
                    rows.push(Row::Inline(i, None));
                }
            }
            i += 1;
        }
        let digits = numbers
            .iter()
            .flatten()
            .flatten()
            .copied()
            .max()
            .unwrap_or(1)
            .max(1)
            .ilog10()
            + 1;
        Self {
            rows,
            hunks,
            column: 14. + 7.5 * digits.max(2) as f32,
            split,
        }
    }
}
