use super::*;

fn grid() -> (Console, Deck, Instant) {
    let (mut c, mut d, t) = connected();
    let mut scan = inventory(&mut c, &mut d, t + IDLE);
    scan["guarded_input"] = true.into();
    scan["terminals"][0]["dimensions"] = json!({"cols":8,"rows":2});
    assert!(c.receive(&d, &scan, t + IDLE));
    (c, d, t + IDLE)
}

#[test]
fn tail_skips_full_screen_padding_but_keeps_internal_spacing_and_selection() {
    let mut screen = screen::Screen::new(Dimensions { cols: 16, rows: 24 });
    screen.feed("\x1b[?1049h  first    \r\n\r\n  last   \r\n   ");
    assert_eq!(screen.tail(12_001), "  first\n\n  last");
    assert_eq!(screen.selection((2, 0), (2, 8)), "  last   ");
    screen.feed("\x1b[2J");
    assert!(screen.tail(12_001).is_empty());
    screen.feed("\x1b[?1049lprompt   \r\n");
    assert_eq!(screen.tail(12_001), "prompt");
}

#[test]
fn only_the_reviewed_selection_is_appended_once_without_sending() {
    let (mut c, mut d, t) = grid();
    d.chats.get_mut("alpha").unwrap().draft = "Keep me".into();
    *c.line = "unsent terminal line".into();
    c.output.screen.as_mut().unwrap().feed("abc東京!");
    c.direct.focused = true;
    c.direct.selection = Some([(0, 6), (0, 4)]);
    c.direct.blur();
    assert!(!c.direct.focused && c.has_selection());
    c.review_output(&d, t);
    assert_eq!(c.draft_review(), Some(("\n\n東京", true, false)));
    assert_eq!(d.chats["alpha"].draft, "Keep me");
    assert!(!c.writing() && !c.can_send() && !c.has_selection());
    c.output.screen.as_mut().unwrap().feed("\r\nchanged");
    c.add_to_draft(&mut d, t);
    c.add_to_draft(&mut d, t);
    assert_eq!(d.chats["alpha"].draft, "Keep me\n\n東京");
    assert_eq!(c.line.as_str(), "unsent terminal line");
    assert!(d.chats["alpha"].pending.is_none() && d.chats["beta"].draft.is_empty());
    assert!(c.request.is_none() && !c.confirming());
}

#[test]
fn tail_uses_visible_cells_and_bounds_unicode_without_exposing_hidden_output() {
    let (mut c, mut d, t) = grid();
    c.output.text = "raw text should never be used for a screen".into();
    c.output
        .screen
        .as_mut()
        .unwrap()
        .feed("abcdefghi\r\n\x1b[8mhidden\x1b[0mOK");
    c.review_output(&d, t);
    assert_eq!(
        c.draft_review(),
        Some(("abcdefghi\n      OK", false, false))
    );
    c.cancel();
    let screen = c.output.screen.as_mut().unwrap();
    screen.feed("\x1b[?1049hpublic\r\nonly");
    c.review_output(&d, t);
    assert_eq!(c.draft_review(), Some(("public\nonly", false, false)));
    c.cancel();
    c.output.screen.as_mut().unwrap().feed("\x1b[?1049l");
    c.output.screen.as_mut().unwrap().feed(&"é".repeat(12_001));
    c.review_output(&d, t);
    let (text, selected, clipped) = c.draft_review().unwrap();
    assert_eq!(text, "é".repeat(12_000));
    assert!(!selected && clipped);
    c.add_to_draft(&mut d, t);
    assert_eq!(d.chats["alpha"].draft.chars().count(), 12_000);
}

#[test]
fn plain_transcript_selection_and_tail_are_bounded_even_after_exit() {
    let (mut c, mut d, t) = connected();
    c.rows[0].mode = Mode::Pipes;
    c.rows[0].state = "exited".into();
    c.rows[0].pid = None;
    c.output.text = format!("prefix{}🤝", "字".repeat(12_000));
    c.output.plain_selection = Some(5..8);
    c.review_output(&d, t);
    assert_eq!(c.draft_review(), Some(("x字字", true, false)));
    c.cancel();
    c.add_to_draft(&mut d, t);
    assert!(d.chats["alpha"].draft.is_empty());
    c.review_output(&d, t);
    let (text, selected, clipped) = c.draft_review().unwrap();
    assert_eq!(text, format!("{}🤝", "字".repeat(11_999)));
    assert!(clipped && !selected);
    c.clear_scrollback(&d);
    assert!(!c.output.text.is_empty());
    c.cancel();
    c.clear_scrollback(&d);
    assert!(c.output.text.is_empty() && c.request.is_none());
}

#[test]
fn draft_review_cannot_turn_into_a_host_action_or_cross_sessions() {
    for case in 0..12 {
        let (mut c, mut d, t) = connected();
        c.output.text = "terminal excerpt".into();
        c.review_output(&d, t);
        assert!(c.confirming());
        match case {
            0 => d.epoch += 1,
            1 => d.active = "beta".into(),
            2 => c.rows[0].pid = Some(42),
            3 => c.rows[0].revision += 1,
            4 => c.rows[0].chat_owned = false,
            5 => c.select(&c.rows[1].key.clone()),
            6 => c.refresh(),
            7 => d.chats.get_mut("alpha").unwrap().draft = "changed".into(),
            8 => d.chats.get_mut("alpha").unwrap().history_unavailable = true,
            9 => assert!(c.stop(&d, t).is_none()),
            10 => assert!(c.interrupt(&d, t).is_none()),
            _ => c.cancel(),
        }
        let now = if case == 10 {
            t + Duration::from_secs(30)
        } else {
            t
        };
        c.add_to_draft(&mut d, now);
        assert_eq!(
            d.chats["alpha"].draft,
            if case == 7 { "changed" } else { "" }
        );
        assert!(d.chats["beta"].draft.is_empty() && !c.writing());
    }
}

#[test]
fn clearing_is_local_and_keeps_live_display_input_modes_and_read_position() {
    let (mut c, mut d, t) = grid();
    *c.line = "unsent".into();
    c.output.cursor = 24;
    c.rows[0].end = 24;
    c.output.text = "old".into();
    c.output.clipped = true;
    c.output
        .screen
        .as_mut()
        .unwrap()
        .feed("old\r\nkept\r\nprompt\x1b[?2004h\x1b[?1h\x1b[3");
    c.direct.selection = Some([(0, 0), (0, 1)]);
    let read = c.update(&mut d, true, t).unwrap();
    c.clear_scrollback(&d);
    assert!(c.output.text.is_empty() && !c.output.clipped && !c.has_selection());
    assert!(c.can_type() && !c.writing() && c.selected().unwrap().running());
    assert_eq!(c.output.cursor, 24);
    assert_eq!(c.line.as_str(), "unsent");
    assert_eq!(read["type"], "terminal:read");
    assert_eq!(read["request_id"], c.request.as_ref().unwrap().id);
    let screen = c.output.screen.as_mut().unwrap();
    assert!(screen.application && screen.bracketed);
    assert_eq!(screen.cursor(), Some((6, 1)));
    screen.feed("1m!");
    assert_eq!(screen.selection((0, 0), (1, 7)), "kept\nprompt!");
    assert_eq!(
        screen.line(1).unwrap().cells[6].style.fg,
        screen::Color::Index(1)
    );
}

#[test]
fn foreign_sessions_hidden_controls_and_overflow_never_enter_a_review() {
    let (mut c, mut d, t) = connected();
    c.output.text = "ordinary".into();
    c.rows[0].chat_owned = false;
    c.review_output(&d, t);
    c.clear_scrollback(&d);
    assert!(!c.confirming() && !c.output.text.is_empty());
    c.rows[0].chat_owned = true;
    for invalid in ["", " \n\t", "ambiguous\u{2066}", "invalid\x01"] {
        c.output.text = invalid.into();
        c.review_output(&d, t);
        assert!(!c.confirming());
    }
    c.output.text = "visible".into();
    d.chats.get_mut("alpha").unwrap().draft = "x".repeat(8 * 1024 * 1024);
    c.review_output(&d, t);
    assert!(!c.confirming() && !c.writing());
}
