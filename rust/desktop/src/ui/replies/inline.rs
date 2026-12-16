use crate::art::{GREEN, PAPER};
use eframe::egui::{Color32, FontId, TextFormat, text::LayoutJob};

pub(super) fn prose(size: f32, strong: bool) -> TextFormat {
    TextFormat {
        font_id: FontId::proportional(size),
        color: if strong { Color32::WHITE } else { PAPER },
        line_height: Some((size * 1.4).round()),
        ..Default::default()
    }
}

fn styled(base: &TextFormat, mark: &str) -> TextFormat {
    let mut style = base.clone();
    if mark.starts_with('`') {
        style.font_id = FontId::monospace((style.font_id.size - 1.).max(12.));
        style.background = Color32::from_gray(39);
        style.background_corner_radius = 3.into();
        style.color = GREEN;
    } else {
        if mark.len() >= 2 {
            style.color = Color32::WHITE;
            style.font_id.size += 1.;
        }
        style.italics |= mark.len() != 2;
    }
    style
}

pub(super) fn layout(source: &str, base: TextFormat) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut start = 0;
    let mut cursor = 0;
    let bytes = source.as_bytes();
    while cursor < bytes.len() && job.sections.len() < 128 {
        let delimiter = bytes[cursor];
        if !matches!(delimiter, b'`' | b'*') {
            cursor += 1;
            continue;
        }
        let open = cursor;
        while bytes.get(cursor) == Some(&delimiter) {
            cursor += 1;
        }
        let mark = &source[open..cursor];
        if mark.len() > 3 || (open > 0 && bytes[open - 1] == b'\\') {
            continue;
        }
        let rest = &source[cursor..];
        let Some(end) = rest.find([delimiter as char, '\n']) else {
            continue;
        };
        let content = &rest[..end];
        let close = cursor + end;
        if end == 0
            || !source[close..].starts_with(mark)
            || bytes.get(close + mark.len()) == Some(&delimiter)
            || (delimiter == b'*'
                && (content.starts_with(char::is_whitespace)
                    || content.ends_with(char::is_whitespace)))
        {
            continue;
        }
        if start < open {
            job.append(&source[start..open], 0., base.clone());
        }
        job.append(content, 0., styled(&base, mark));
        cursor = close + mark.len();
        start = cursor;
    }
    if start < source.len() || job.sections.is_empty() {
        job.append(&source[start..], 0., base);
    }
    job
}
