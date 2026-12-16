use super::*;
use crate::deck::Deck;
use serde_json::json;

const SAMPLE: &str = "# Review **today**\n\n- choose *one*\n  2. `fixture`\n> a quote\n\n\
    | Item | Count |\n| :--- | ---: |\n| tea\\|mint | 42 |\n| `x|y` | 0 |\n\n\
    ```rust\r\n\tlet title = \"नेपाल\";  \r\n\r\n```\r\n\
    [external](https://example.invalid) ![picture](data:image/example) <b>literal</b>";

fn frame(ctx: &Context, width: f32, text: &str, live: bool, events: Vec<Event>) -> FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 4000.))),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| {
        show(ui, "chat 1", text, live);
        assert!(ui.min_rect().right() <= width + 1., "{:?}", ui.min_rect());
    });
    out.textures_delta.clear();
    assert!(out.platform_output.commands.iter().all(|cmd| matches!(
        cmd,
        OutputCommand::CopyText(_) | OutputCommand::TextSelectionSettled(_)
    )));
    out
}

fn label<'a>(out: &'a FullOutput, text: &str) -> Option<&'a epaint::TextShape> {
    out.shapes.iter().find_map(|item| match &item.shape {
        Shape::Text(t) if t.galley.text() == text => Some(t),
        _ => None,
    })
}

fn click(ctx: &Context, width: f32, text: &str, live: bool, button: &str) -> FullOutput {
    let first = frame(ctx, width, text, live, vec![]);
    assert!(first.platform_output.commands.is_empty());
    let pos = label(&first, button)
        .unwrap_or_else(|| panic!("Missing {button}"))
        .visual_bounding_rect()
        .center();
    let mut events = vec![Event::PointerMoved(pos)];
    for pressed in [true, false] {
        events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    frame(ctx, width, text, live, events)
}

#[test]
fn blocks_distinguish_real_structure_and_keep_literal_content() {
    let parsed = blocks::parse(SAMPLE).unwrap();
    assert!(matches!(parsed[0], Block::Heading(1, "Review **today**")));
    assert!(matches!(
        parsed[1],
        Block::Item {
            indent: 0,
            marker: "•",
            text: "choose *one*"
        }
    ));
    assert!(matches!(
        parsed[2],
        Block::Item {
            indent: 2,
            marker: "2.",
            text: "`fixture`"
        }
    ));
    assert!(matches!(parsed[3], Block::Quote("a quote")));
    let Block::Table { columns, rows } = &parsed[4] else {
        panic!()
    };
    assert_eq!(columns, &[Align::Min, Align::Max]);
    assert_eq!(rows[1], ["tea\\|mint", "42"]);
    assert_eq!(rows[2], ["`x|y`", "0"]);
    assert!(matches!(
        parsed[5],
        Block::Code {
            language: "rust",
            body: "\tlet title = \"नेपाल\";  \r\n\r\n",
            closed: true
        }
    ));
    assert!(matches!(parsed[6],Block::Text(s) if s.ends_with("<b>literal</b>")));
    let parsed = blocks::parse("before\n````\n```\n# literal\n````\nafter").unwrap();
    assert!(matches!(
        parsed.as_slice(),
        [
            Block::Text("before"),
            Block::Code {
                body: "```\n# literal\n",
                closed: true,
                ..
            },
            Block::Text("after")
        ]
    ));
}

#[test]
fn styling_is_local_and_malformed_delimiters_are_literal() {
    let styled = layout("**plain** *slant* `**code**` 🌏", prose(15., false));
    assert_eq!(styled.text, "plain slant **code** 🌏");
    assert!(styled.sections[0].format.font_id.size > 15.);
    assert!(styled.sections[2].format.italics);
    assert_eq!(
        styled.sections[4].format.font_id.family,
        FontFamily::Monospace
    );
    for s in [
        "1 * 2 * 3",
        "**open",
        "`open",
        "1**",
        "x *y\nz*",
        "a\\*b",
        "é*",
    ] {
        assert_eq!(layout(s, prose(15., false)).text, s);
    }
    let code = "let café = \"♻️\"; // keep 3\nfn main() {}\n";
    assert!(code::highlight(code, "rust").sections.len() > 3);
    for language in [
        "rust",
        "py",
        "bash",
        "JS",
        "typescript",
        "powershell",
        "unknown",
    ] {
        assert_eq!(code::highlight(code, language).text, code);
    }
}

#[test]
fn commands_carry_the_exact_response_or_code_only_on_explicit_clicks() {
    for width in [176., 320., 760.] {
        for (name, payload) in [
            ("Copy response", SAMPLE),
            ("Copy code", "\tlet title = \"नेपाल\";  \r\n\r\n"),
        ] {
            let ctx = Context::default();
            let clicked = click(&ctx, width, SAMPLE, false, name);
            assert_eq!(
                clicked.platform_output.commands,
                [OutputCommand::CopyText(payload.into())]
            );
            let idle = frame(&ctx, width, SAMPLE, false, vec![]);
            assert!(idle.platform_output.commands.is_empty());
        }
    }
}

#[test]
fn visible_prose_can_be_selected_without_copying_markdown() {
    let ctx = Context::default();
    let text = "Choose **a word** here";
    let draw = |events| frame(&ctx, 460., text, false, events);
    let out = draw(vec![]);
    let rect = label(&out, "Choose a word here")
        .unwrap()
        .visual_bounding_rect();
    let start = rect.left_center() + vec2(1., 0.);
    let end = rect.right_center() - vec2(1., 0.);
    let mouse = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    draw(vec![Event::PointerMoved(start), mouse(start, true)]);
    draw(vec![Event::PointerMoved(end)]);
    draw(vec![mouse(end, false)]);
    let selected = draw(vec![Event::Copy]);
    assert_eq!(
        selected.platform_output.commands,
        [OutputCommand::CopyText("Choose a word here".into())]
    );
}

#[test]
fn keyboard_access_does_not_need_a_mouse_or_a_real_clipboard() {
    let ctx = Context::default();
    let text = "A **short** reply";
    let draw = |events| frame(&ctx, 420., text, false, events);
    let key = |key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    draw(vec![]);
    draw(vec![key(Key::Tab)]);
    let copy = draw(vec![key(Key::Enter)]);
    assert_eq!(
        copy.platform_output.commands,
        [OutputCommand::CopyText(text.into())]
    );
}

#[test]
fn headings_code_tables_and_controls_have_accessible_semantics() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let out = frame(&ctx, 760., SAMPLE, false, vec![]);
    for value in [
        "Review today",
        "Item",
        "Count",
        "tea|mint",
        "x|y",
        "a quote",
    ] {
        assert!(label(&out, value).is_some(), "{value}");
    }
    let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
    let has = |role| nodes.iter().any(|(_, n)| n.role() == role);
    assert!(has(Role::Heading) && has(Role::Table) && has(Role::Code));
    assert!(has(Role::ColumnHeader) && has(Role::Cell) && has(Role::Row));
    assert!(!has(Role::Link) && !has(Role::Image));
    for title in ["Copy code", "Copy response", "Show source"] {
        assert!(
            nodes
                .iter()
                .any(|(_, n)| n.role() == Role::Button && n.label() == Some(title))
        );
    }
}

#[test]
fn source_mode_is_local_to_a_reply_and_preserves_the_original() {
    let ctx = Context::default();
    let switch = click(&ctx, 440., SAMPLE, false, "Show source");
    assert!(switch.platform_output.commands.is_empty());
    let shown = frame(&ctx, 440., SAMPLE, false, vec![]);
    assert!(label(&shown, SAMPLE).is_some());
    assert!(label(&shown, "Show formatted").is_some());
    let mut other = ctx.run_ui(RawInput::default(), |ui| show(ui, "chat 2", SAMPLE, false));
    other.textures_delta.clear();
    assert!(label(&other, "Show formatted").is_none());
    assert!(label(&other, "Copy code").is_some());
}

#[test]
fn long_code_is_expandable_and_copy_is_never_the_preview() {
    let body = "print('a')\n".repeat(30) + "# last line\n";
    let text = format!("~~~py\n{body}~~~");
    let ctx = Context::default();
    let first = frame(&ctx, 460., &text, false, vec![]);
    assert!(label(&first, "Show all 31 lines").is_some());
    assert!(label(&first, body.trim_end()).is_none());
    let copied = click(&ctx, 460., &text, false, "Copy code");
    assert_eq!(
        copied.platform_output.commands,
        [OutputCommand::CopyText(body.clone())]
    );
    let _ = click(&ctx, 460., &text, false, "Show all 31 lines");
    let full = frame(&ctx, 460., &text, false, vec![]);
    assert!(label(&full, body.trim_end()).is_some());
    assert!(label(&full, "Collapse code").is_some());
    let streaming = frame(&ctx, 460., &text, true, vec![]);
    assert!(label(&streaming, "Collapse code").is_none());
    assert!(label(&streaming, body.trim_end()).is_some());
}

#[test]
fn saved_and_streaming_replies_use_the_deck_text_without_touching_it() {
    let mut deck = Deck::default();
    deck.online(1);
    deck.ingest(
        json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a","title":"Test"}]}),
    );
    deck.ingest(json!({"type":"chat:session","session":{"id":"a","messages":[{"role":"assistant","text":SAMPLE}],
        "model_route":{"provider":"test","model":"small"},"runtime":{"active_run_id":""}}}));
    let saved = &deck.current().unwrap().lines[0];
    let copied = click(
        &Context::default(),
        540.,
        &saved.text,
        false,
        "Copy response",
    );
    assert_eq!(
        copied.platform_output.commands,
        [OutputCommand::CopyText(SAMPLE.into())]
    );
    deck.chats.get_mut("a").unwrap().draft = "Prompt".into();
    let ticket = deck.submit().unwrap();
    deck.ingest(json!({"type":"start","session_id":"a","run_id":"r","admission_id":"m","ticket_id":ticket["ticket_id"]}));
    let partial = "# Heading\n```py\nprint('🧪')\n";
    deck.ingest(json!({"type":"token","session_id":"a","run_id":"r","token":partial}));
    let pending = deck.current().unwrap().pending.as_ref().unwrap();
    let live = click(
        &Context::default(),
        440.,
        &pending.reply,
        true,
        "Copy so far",
    );
    assert!(label(&live, "Copy code").is_none());
    assert!(label(&live, "Unfinished code block").is_some());
    assert_eq!(
        live.platform_output.commands,
        [OutputCommand::CopyText(partial.into())]
    );
    let final_text = format!("{partial}```\n");
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","text":final_text}));
    let chat = deck.current().unwrap();
    assert!(chat.pending.is_none());
    assert!(chat.lines[1].user);
    assert_eq!(chat.lines[2].text, final_text);
    let copied = click(
        &Context::default(),
        440.,
        &chat.lines[2].text,
        false,
        "Copy code",
    );
    assert_eq!(
        copied.platform_output.commands,
        [OutputCommand::CopyText("print('🧪')\n".into())]
    );
}

#[test]
fn oversized_and_malformed_tables_fall_back_without_losing_cells() {
    for s in [
        "x|y\n---|---\na|b|c",
        "x|y\n---|---|---\na|b|c",
        "x|y\n---|---\n`a|b",
    ] {
        assert!(blocks::parse(s).is_none());
    }
    assert!(blocks::parse(&("x|y\n---|---\n".to_owned() + &"1|2\n".repeat(128))).is_none());
    assert!(blocks::parse(&"- note\n".repeat(193)).is_none());
    assert!(blocks::parse(&"\n".repeat(1025)).is_none());
    assert!(
        layout(&"*a* ".repeat(1024), prose(15., false))
            .sections
            .len()
            <= 130
    );
    assert!(
        code::highlight(&"true ".repeat(1024), "json")
            .sections
            .len()
            <= 258
    );
}

#[test]
fn long_plain_pages_keep_unicode_and_every_byte_including_crlf() {
    let source = "x".repeat(PAGE - 1) + "🌏" + &"y".repeat(PAGE - 4) + "\r\n" + &"🎉".repeat(13000);
    assert!(blocks::parse(&source).is_none());
    let mut result = String::new();
    for i in 0..source.len().div_ceil(PAGE) {
        let chunk = &source[page_boundary(&source, i)..page_boundary(&source, i + 1)];
        assert!(!chunk.ends_with('\r') && chunk.len() <= PAGE + 3);
        result.push_str(chunk);
    }
    assert_eq!(source, result);
    let copied = click(&Context::default(), 760., &source, false, "Copy response");
    assert_eq!(
        copied.platform_output.commands,
        [OutputCommand::CopyText(source)]
    );
}
