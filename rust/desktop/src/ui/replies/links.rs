use super::{Block, MUTED, blocks};
use eframe::egui::*;
use url::Url;

const LIMIT: usize = 16;
const MAX_ADDRESS: usize = 4096;

fn canonical(input: &str) -> Option<String> {
    if input.len() > MAX_ADDRESS
        || input.contains(['\\', '<', '>', '"', '`'])
        || input.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let (scheme, rest) = input.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || authority.is_empty()
        || authority.contains('@')
    {
        return None;
    }
    let url = Url::parse(input).ok()?;
    (url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().is_ascii()
        && url.as_str().len() <= MAX_ADDRESS)
        .then(|| url.into())
}

fn collect(line: &str, found: &mut Vec<String>) {
    if line.starts_with("    ") || line.starts_with('\t') || !line.contains("://") {
        return;
    }
    let mut rest = line;
    while found.len() < LIMIT
        && let Some(index) = rest.find(['`', '[', '<', 'h', 'H'])
    {
        rest = &rest[index..];
        let start = line.len() - rest.len();
        let previous = line[..start].chars().next_back();
        let candidate = if rest.starts_with('`') {
            let count = rest.bytes().take_while(|b| *b == b'`').count();
            let (mark, after) = rest.split_at(count);
            let Some((_, tail)) = after.split_once(mark) else {
                break;
            };
            rest = tail;
            continue;
        } else if let Some(after) = rest.strip_prefix('[') {
            let Some(close) = after.find(']') else {
                break;
            };
            rest = &after[close + 1..];
            let Some(href) = rest.strip_prefix('(') else {
                continue;
            };
            let mut depth = 0;
            let Some(end) = href.find(|c| match c {
                '(' => {
                    depth += 1;
                    false
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    false
                }
                ')' => true,
                _ => false,
            }) else {
                break;
            };
            rest = &href[end + 1..];
            if matches!(previous, Some('!' | '\\')) {
                continue;
            }
            &href[..end]
        } else if let Some(after) = rest.strip_prefix('<') {
            let Some((url, tail)) = after.split_once('>') else {
                break;
            };
            rest = tail;
            url
        } else if previous.is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '*' | '"'))
            && rest
                .get(..4)
                .is_some_and(|s| s.eq_ignore_ascii_case("http"))
        {
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
                .unwrap_or(rest.len());
            let (url, tail) = rest.split_at(end);
            rest = tail;
            let url = url.trim_end_matches(['.', ',', ';', '!', '*', ']']);
            if url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
                &url[..url.len() - 1]
            } else {
                url
            }
        } else {
            rest = &rest[1..];
            continue;
        };
        if let Some(url) = canonical(candidate)
            && !found.contains(&url)
        {
            found.push(url);
        }
    }
}

fn destinations(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    if source.contains("://")
        && let Some(items) = blocks::parse(source)
    {
        for item in items {
            match item {
                Block::Code { .. } => (),
                Block::Table { rows, .. } => {
                    for cell in rows.into_iter().flatten() {
                        collect(cell, &mut found);
                    }
                }
                Block::Text(text)
                | Block::Quote(text)
                | Block::Heading(_, text)
                | Block::Item { text, .. } => {
                    for line in text.lines() {
                        collect(line, &mut found);
                    }
                }
            }
            if found.len() == LIMIT {
                break;
            }
        }
    }
    found
}

#[cfg(target_os = "macos")]
fn open_external(address: &str) -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let exact = NSString::from_str(address);
    NSURL::URLWithString(&exact).is_some_and(|url| {
        url.absoluteString().as_deref() == Some(&*exact)
            && NSWorkspace::sharedWorkspace().openURL(&url)
    })
}

#[derive(Clone, Copy)]
struct Review {
    index: usize,
    frame: u64,
    message: Option<&'static str>,
}

pub(super) fn controls(ui: &mut Ui, text: &str, inactive: bool) {
    if inactive || !ui.is_enabled() {
        return;
    }
    #[cfg(target_os = "macos")]
    let open = Some(open_external as fn(&str) -> bool);
    #[cfg(not(target_os = "macos"))]
    let open = None;
    panel(ui, text, open);
}

fn panel(ui: &mut Ui, text: &str, open: Option<fn(&str) -> bool>) {
    let links = destinations(text);
    if links.is_empty() {
        return;
    }
    let id = ui.make_persistent_id(("reply-links", text));
    let frame = ui.ctx().cumulative_frame_nr();
    let prior = ui
        .data(|d| d.get_temp::<Review>(id))
        .filter(|r| r.index < links.len() && frame.saturating_sub(r.frame) <= 1);
    let label = if prior.is_some() {
        "Hide links"
    } else {
        "Review links…"
    };
    if ui
        .add(
            Button::new(RichText::new(label).size(11.5).color(MUTED))
                .frame_when_inactive(false)
                .wrap(),
        )
        .clicked()
    {
        ui.data_mut(|d| {
            if prior.is_none() {
                d.insert_temp(
                    id,
                    Review {
                        index: 0,
                        frame,
                        message: None,
                    },
                );
            } else {
                d.remove::<Review>(id);
            }
        });
        ui.ctx().request_repaint();
        return;
    }
    let Some(mut review) = prior else {
        return;
    };
    review.frame = frame;
    let selected = review.index;
    let address = &links[selected];
    ui.end_row();
    let width = ui.max_rect().width();
    let mut dismiss = false;
    ui.allocate_ui_with_layout(vec2(width, 0.), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.push_id((id, selected), |ui| {
            if links.len() > 1 {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!("Link {} of {}", review.index + 1, links.len()));
                    if ui
                        .add_enabled(review.index > 0, Button::new("Previous").small())
                        .clicked()
                    {
                        review.index -= 1;
                        review.message = None;
                    }
                    if ui
                        .add_enabled(review.index + 1 < links.len(), Button::new("Next").small())
                        .clicked()
                    {
                        review.index += 1;
                        review.message = None;
                    }
                });
            }
            if review.index != selected {
                ui.ctx().request_repaint();
                return;
            }
            ui.label("Check the full address from this reply.");
            ui.add(
                Label::new(RichText::new(address).monospace())
                    .wrap()
                    .selectable(true),
            );
            ui.horizontal_wrapped(|ui| {
                if let Some(open) = open
                    && review.message.is_none()
                    && ui.button("Open in browser").clicked()
                {
                    review.message = Some(
                        if canonical(address).as_ref() == Some(address) && open(address) {
                            "Sent to your browser."
                        } else {
                            "Couldn’t open the address. You can copy it instead."
                        },
                    );
                }
                if ui.button("Copy address").clicked() {
                    ui.ctx().copy_text(address.clone());
                }
                dismiss = ui
                    .button(if review.message.is_some() {
                        "Done"
                    } else {
                        "Cancel"
                    })
                    .clicked();
            });
            if let Some(message) = review.message {
                ui.weak(message);
            }
        });
    });
    ui.data_mut(|d| {
        if dismiss {
            d.remove::<Review>(id);
        } else {
            d.insert_temp(id, review);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_destinations_are_eligible_and_full_address_is_canonical() {
        assert_eq!(
            canonical("HTTPS://EXAMPLE.invalid:443/a/../b?q=1#two").as_deref(),
            Some("https://example.invalid/b?q=1#two")
        );
        assert_eq!(
            canonical("https://bücher.invalid/café").as_deref(),
            Some("https://xn--bcher-kva.invalid/caf%C3%A9")
        );
        for value in [
            "file:///tmp/a",
            "mailto:a@example.invalid",
            "//example.invalid",
            "javascript:alert(0)",
            "http:///example.invalid",
            "http://",
            "https://user@example.invalid",
            "https://@example.invalid",
            "https://example.invalid:70000/",
            "http://example.invalid/a b",
            "http://example.invalid/\n",
            "http://example.invalid/\u{202e}file",
            "https://example.invalid\\x",
        ] {
            assert!(canonical(value).is_none(), "{value:?}");
        }
        assert!(
            canonical(&format!(
                "https://example.invalid/{}",
                "x".repeat(MAX_ADDRESS)
            ))
            .is_none()
        );
    }

    #[test]
    fn link_labels_images_code_and_oversized_fallback_never_supply_a_destination() {
        let text = "[https://label.invalid](https://target.invalid/a_(b)) and https://two.invalid.\n\n\
            <http://third.invalid> https://two.invalid/\n\n\
            ![photo](https://image.invalid/) `https://code.invalid`\n\n\
            ~~~text\n[code](https://fenced.invalid)\n~~~\n";
        assert_eq!(
            destinations(text),
            [
                "https://target.invalid/a_(b)",
                "https://two.invalid/",
                "http://third.invalid/"
            ]
        );
        assert!(
            destinations("    http://indented.invalid\n\n```\nhttps://unfinished.invalid")
                .is_empty()
        );
        assert!(destinations(&text.repeat(1024)).is_empty());
        let many: String = (0..30)
            .map(|n| format!("https://example.invalid/{n} "))
            .collect();
        assert_eq!(destinations(&many).len(), LIMIT);
    }

    thread_local! {
        static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn pretend(address: &str) -> bool {
        OPENED.with(|log| log.borrow_mut().push(address.into()));
        false
    }

    fn draw(ctx: &Context, text: &str, action: Option<Pos2>) -> FullOutput {
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(230., 820.))),
            ..Default::default()
        };
        if let Some(pos) = action {
            raw.events.push(Event::PointerMoved(pos));
            for pressed in [true, false] {
                raw.events.push(Event::PointerButton {
                    pos,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                });
            }
        }
        let mut out = ctx.run_ui(raw, |ui| {
            ui.horizontal_wrapped(|ui| panel(ui, text, Some(pretend)));
            assert!(ui.min_rect().right() <= 231.);
        });
        out.textures_delta.clear();
        assert!(out.platform_output.commands.is_empty());
        out
    }

    fn locate(out: &FullOutput, label: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| {
            let Shape::Text(text) = &s.shape else {
                return None;
            };
            (text.galley.text() == label).then(|| text.visual_bounding_rect().center())
        })
    }

    #[test]
    fn explicit_review_and_confirmation_are_bound_to_one_exact_reply_and_url() {
        let ctx = Context::default();
        OPENED.with(|log| log.borrow_mut().clear());
        let text = "[example.invalid](https://Target.invalid/a/../b?one=two#section)";
        let address = "https://target.invalid/b?one=two#section";
        let idle = draw(&ctx, text, None);
        assert!(locate(&idle, "Open in browser").is_none());
        let review = locate(&idle, "Review links…").unwrap();
        draw(&ctx, text, Some(review));
        let details = draw(&ctx, text, None);
        assert!(locate(&details, address).is_some());
        let open = locate(&details, "Open in browser").unwrap();
        let other = draw(&ctx, "https://other.invalid", Some(open));
        assert!(locate(&other, "Open in browser").is_none());
        let idle = draw(&ctx, text, None);
        assert!(locate(&idle, address).is_none());
        draw(&ctx, text, Some(review));
        let details = draw(&ctx, text, None);
        let cancel = locate(&details, "Cancel").unwrap();
        draw(&ctx, text, Some(cancel));
        assert!(locate(&draw(&ctx, text, None), address).is_none());
        draw(&ctx, text, Some(review));
        draw(&ctx, text, None);
        OPENED.with(|log| assert!(log.borrow().is_empty()));
        draw(&ctx, text, Some(open));
        let failed = draw(&ctx, text, None);
        assert!(locate(&failed, "Open in browser").is_none());
        OPENED.with(|log| assert_eq!(log.take(), [address]));
    }

    #[test]
    fn partial_replies_and_file_previews_stay_inert() {
        let ctx = Context::default();
        for live in [true, false] {
            let text = "https://example.invalid/";
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                if live {
                    super::super::show(ui, "test", text, true)
                } else {
                    super::super::preview(ui, text)
                }
            });
            out.textures_delta.clear();
            assert!(locate(&out, "Review links…").is_none());
            assert!(out.platform_output.commands.is_empty());
        }
    }
}
