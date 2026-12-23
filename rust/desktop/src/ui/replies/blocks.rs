use eframe::egui::Align;

const MAX_BLOCKS: usize = 192;
const MAX_LINES: usize = 1024;
const MAX_CELLS: usize = 256;
const MAX_COLUMNS: usize = 12;

#[derive(Debug)]
pub(super) enum Block<'a> {
    Text(&'a str),
    Heading(usize, &'a str),
    Quote(&'a str),
    Item {
        indent: usize,
        marker: &'a str,
        text: &'a str,
    },
    Code {
        language: &'a str,
        body: &'a str,
        closed: bool,
    },
    Table {
        columns: Vec<Align>,
        rows: Vec<Vec<&'a str>>,
    },
}

fn line(input: &str) -> (&str, &str) {
    match input.split_once('\n') {
        Some((line, rest)) => (line.strip_suffix('\r').unwrap_or(line), rest),
        None => (input, ""),
    }
}

fn fence(input: &str) -> Option<(&str, &str)> {
    let s = input.trim_start();
    let ch = s.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = s.bytes().take_while(|&b| b == ch as u8).count();
    (count >= 3).then(|| (&s[..count], s[count..].trim()))
}

fn code<'a>(marker: &str, language: &'a str, body: &'a str) -> (Block<'a>, &'a str) {
    let mut rest = body;
    while !rest.is_empty() {
        let (row, tail) = line(rest);
        if let Some((end, "")) = fence(row)
            && end.starts_with(marker)
        {
            return (
                Block::Code {
                    language,
                    body: &body[..body.len() - rest.len()],
                    closed: true,
                },
                tail,
            );
        }
        rest = tail;
    }
    (
        Block::Code {
            language,
            body,
            closed: false,
        },
        "",
    )
}

fn item(row: &str) -> Option<Block<'_>> {
    let trimmed = row.trim_start();
    let split = trimmed.find([' ', '\t'])?;
    let marker = &trimmed[..split];
    let marker = match marker {
        "-" | "+" | "*" => "•",
        s if s.strip_suffix(['.', ')']).is_some_and(|n| {
            !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit())
        }) =>
        {
            s
        }
        _ => return None,
    };
    let indent = row[..row.len() - trimmed.len()]
        .chars()
        .map(|ch| if ch == '\t' { 4 } else { 1 })
        .sum();
    Some(Block::Item {
        indent,
        marker,
        text: trimmed[split..].trim_start(),
    })
}

fn cells(row: &str) -> Option<Vec<&str>> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut cells = Vec::new();
    for (i, b) in row.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'`' {
            quoted = !quoted;
        } else if b == b'|' && !quoted {
            if cells.len() == MAX_COLUMNS {
                return None;
            }
            cells.push(row[start..i].trim());
            start = i + 1;
        }
    }
    if start < row.len() {
        cells.push(row[start..].trim());
    }
    (!quoted && (2..=MAX_COLUMNS).contains(&cells.len())).then_some(cells)
}

fn alignment(s: &str) -> Option<Align> {
    let dashes = s.strip_prefix(':').unwrap_or(s);
    let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
    if dashes.len() < 3 || !dashes.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (s.starts_with(':'), s.ends_with(':')) {
        (true, true) => Align::Center,
        (false, true) => Align::Max,
        _ => Align::Min,
    })
}

fn table<'a>(header: &'a str, rest: &'a str, budget: &mut usize) -> Option<(Block<'a>, &'a str)> {
    let (divider, mut rest) = line(rest);
    let columns = cells(divider)?
        .into_iter()
        .map(alignment)
        .collect::<Option<Vec<_>>>()?;
    let headings = cells(header)?;
    if headings.len() != columns.len() {
        return None;
    }
    let mut rows = vec![headings];
    while !rest.is_empty() {
        let (row, tail) = line(rest);
        if !row.contains('|') || fence(row).is_some() {
            break;
        }
        let values = cells(row)?;
        if values.len() != columns.len() || (rows.len() + 1) * columns.len() > *budget {
            return None;
        }
        rows.push(values);
        rest = tail;
    }
    *budget = budget.checked_sub(rows.len() * columns.len())?;
    Some((Block::Table { columns, rows }, rest))
}

pub(super) fn parse(input: &str) -> Option<Vec<Block<'_>>> {
    if input.len() > 64 * 1024 || input.lines().take(MAX_LINES + 1).count() > MAX_LINES {
        return None;
    }
    let mut out = Vec::new();
    let mut rest = input;
    let mut budget = MAX_CELLS;
    let mut paragraph = None;
    while !rest.is_empty() {
        let start = input.len() - rest.len();
        let (row, tail) = line(rest);
        let trimmed = row.trim_start();
        rest = tail;
        let block = if trimmed.is_empty() {
            None
        } else if let Some((marker, language)) = fence(row) {
            if language.len() > 32
                || !language
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"#+._-".contains(&b))
            {
                return None;
            }
            let (block, next) = code(marker, language, rest);
            rest = next;
            Some(block)
        } else if let Some(text) = trimmed.strip_prefix('>') {
            Some(Block::Quote(text.strip_prefix(' ').unwrap_or(text)))
        } else if let Some(item) = item(row) {
            Some(item)
        } else if let Some((marks, title)) = trimmed.split_once([' ', '\t'])
            && (1..=6).contains(&marks.len())
            && marks.bytes().all(|b| b == b'#')
        {
            Some(Block::Heading(marks.len(), title))
        } else if row.contains('|') && line(rest).0.contains("---") && line(rest).0.contains('|') {
            let (block, next) = table(row, rest, &mut budget)?;
            rest = next;
            Some(block)
        } else {
            paragraph.get_or_insert(start);
            continue;
        };
        if let Some(begin) = paragraph.take() {
            out.push(Block::Text(
                input[begin..start].trim_end_matches(['\r', '\n']),
            ));
        }
        out.extend(block);
        if out.len() > MAX_BLOCKS {
            return None;
        }
    }
    if let Some(begin) = paragraph {
        out.push(Block::Text(input[begin..].trim_end_matches(['\r', '\n'])));
    }
    (!out.is_empty() && out.len() <= MAX_BLOCKS).then_some(out)
}
