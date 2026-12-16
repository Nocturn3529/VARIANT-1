use super::*;

const PREVIEW: usize = 22;

fn keywords(language: &str) -> &'static str {
    match language {
        "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" => {
            "as async await break case catch class const continue default do else export extends false finally for from function if import in interface let new null of return static switch this throw true try type typeof undefined var void while yield"
        }
        "rs" | "rust" => {
            "as async await break const continue crate dyn else enum false fn for if impl in let loop match mod move mut pub ref return self static struct super trait true type use where while"
        }
        "py" | "python" => {
            "and as assert async await break class continue def del elif else except False finally for from if import in is lambda None nonlocal not or pass raise return True try while with yield"
        }
        "bash" | "sh" | "zsh" => {
            "case do done elif else esac export fi for function if in local then until while"
        }
        "powershell" | "ps1" => {
            "begin break catch class continue do else elseif end exit filter finally for foreach from function if in param process return static switch throw trap try until using var while"
        }
        "json" => "true false null",
        _ => "",
    }
}

fn string_end(source: &str, quote: char) -> usize {
    let mut escaped = false;
    for (i, ch) in source.char_indices().skip(1) {
        if ch == '\n' {
            return i;
        }
        if !escaped && ch == quote {
            return i + 1;
        }
        escaped = !escaped && ch == '\\';
    }
    source.len()
}

pub(super) fn highlight(body: &str, language: &str) -> text::LayoutJob {
    let base = TextFormat::simple(FontId::monospace(13.), PAPER);
    let language = language.to_ascii_lowercase();
    let words = keywords(&language);
    if words.is_empty() || body.len() > 16 * 1024 {
        return text::LayoutJob::simple_format(body.into(), base);
    }
    let hash = matches!(
        language.as_str(),
        "python" | "py" | "sh" | "bash" | "zsh" | "ps1" | "powershell"
    );
    let mut start = 0;
    let mut rest = body;
    let mut job = text::LayoutJob::default();
    while !rest.is_empty() && job.sections.len() < 256 {
        let index = body.len() - rest.len();
        let ch = rest.as_bytes()[0];
        let (len, color) = if (hash && ch == b'#') || (!hash && rest.starts_with("//")) {
            (rest.find('\n').unwrap_or(rest.len()), MUTED)
        } else if matches!(ch, b'\'' | b'"' | b'`') {
            (
                string_end(rest, ch as char),
                Color32::from_rgb(183, 224, 134),
            )
        } else if ch.is_ascii_alphanumeric() || ch == b'_' {
            let len = rest
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            if ch.is_ascii_digit() {
                (len, Color32::from_rgb(245, 193, 119))
            } else if words.split_ascii_whitespace().any(|w| w == &rest[..len]) {
                (len, Color32::from_rgb(152, 199, 255))
            } else {
                rest = &rest[len..];
                continue;
            }
        } else {
            rest = &rest[rest.ceil_char_boundary(1)..];
            continue;
        };
        if start < index {
            job.append(&body[start..index], 0., base.clone());
        }
        job.append(
            &rest[..len],
            0.,
            TextFormat {
                color,
                ..base.clone()
            },
        );
        rest = &rest[len..];
        start = index + len;
    }
    if start < body.len() {
        job.append(&body[start..], 0., base);
    }
    job
}

pub(super) fn show(ui: &mut Ui, language: &str, body: &str, closed: bool, live: bool) {
    Frame::NONE
        .fill(PANEL)
        .corner_radius(7)
        .stroke(Stroke::new(1., EDGE))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let name = if language.is_empty() {
                    "Code"
                } else {
                    language
                };
                ui.label(RichText::new(name).size(12.).color(MUTED).monospace());
                if closed && !body.is_empty() {
                    copy(ui, "Copy code", body);
                } else if !closed {
                    ui.weak("Unfinished code block");
                }
            });
            if body.is_empty() {
                return;
            }
            let lines = body.lines().count();
            let fold = closed && !live && lines > PREVIEW;
            let id = ui.make_persistent_id("expanded");
            let expanded = fold && ui.data(|d| d.get_temp::<bool>(id).unwrap_or_default());
            let shown = if fold && !expanded {
                &body[..body.match_indices('\n').nth(PREVIEW - 1).unwrap().0 + 1]
            } else {
                body
            };
            let visible = shown
                .strip_suffix("\r\n")
                .or_else(|| shown.strip_suffix('\n'))
                .unwrap_or(shown);
            let job = highlight(visible, if live || !closed { "" } else { language });
            let code = ui.add(Label::new(job).selectable(true).wrap());
            ui.ctx().accesskit_node_builder(code.id, |node| {
                node.set_role(Role::Code);
            });
            if fold {
                let title = if expanded {
                    "Collapse code".into()
                } else {
                    format!("Show all {lines} lines")
                };
                let toggle = ui.small_button(title);
                ui.ctx()
                    .accesskit_node_builder(toggle.id, |node| node.set_expanded(expanded));
                if toggle.clicked() {
                    ui.data_mut(|d| d.insert_temp(id, !expanded));
                }
            }
        });
}
