use super::*;
use serde_json::json;

fn page(start: u64, stream: &str, bytes: &[u8]) -> Value {
    let stop = start + bytes.len() as u64;
    json!({"schema":"variant1.execution-output-page.v1","entity":{"kind":"terminal","id":"A"},
        "after_cursor":start,"next_cursor":stop,"end_cursor":stop,"more":false,
        "frames":[{"start_cursor":start,"end_cursor":stop,"stream":stream,"bytes":bytes.len(),
        "data_base64":STANDARD.encode(bytes),"text":"wrong"}]})
}

#[test]
fn split_pty_frames_apply_to_the_grid_only_after_the_whole_page_is_validated() {
    let mut output = Output {
        screen: Some(Screen::new(super::super::Dimensions { cols: 12, rows: 4 })),
        ..Output::default()
    };
    for byte in "\x1b[?1049h\x1b[3;4H\x1b[31m東京\x1b]52;c;skip\x1b\\".as_bytes() {
        output
            .append(&page(output.cursor, "terminal", &[*byte]), "terminal", "A")
            .unwrap();
    }
    let cursor = output.cursor;
    let mut invalid = page(cursor, "terminal", b"\x1b[?1049l");
    invalid["frames"]
        .as_array_mut()
        .unwrap()
        .push(page(0, "terminal", b"x")["frames"][0].clone());
    assert!(output.append(&invalid, "terminal", "A").is_none());
    let screen = output.screen.as_ref().unwrap();
    assert_eq!(output.cursor, cursor);
    assert!(screen.alternate_screen());
    assert_eq!(screen.selection((2, 3), (2, 11)), "東京");
    assert_eq!(screen.cursor(), Some((7, 2)));
}

#[test]
fn utf8_and_control_sequences_survive_split_frame_boundaries_as_plain_output() {
    let mut output = Output::default();
    let input = "progress 1\rprogress 2\r\n\x1b[37m東京\x1b[0m\n\x1b]52;c;fake data\x07text\x08t\n\x1b]0;hidden\x1b\\abc\u{202e}d";
    for byte in input.as_bytes() {
        assert!(
            output
                .append(&page(output.cursor, "terminal", &[*byte]), "terminal", "A")
                .is_some()
        );
    }
    assert_eq!(output.text, "progress 2\n東京\ntext\nabcd");
    assert_eq!(output.cursor, input.len() as u64);
    assert!(!output.clipped);
}

#[test]
fn validates_scope_and_whole_page_before_consuming_any_bytes() {
    for (key, value) in [
        ("/after_cursor", json!(1)),
        ("/entity/id", json!("B")),
        ("/entity/kind", json!("process")),
        ("/next_cursor", json!(8)),
        ("/frames/0/start_cursor", json!(2)),
        ("/frames/0/data_base64", json!("abcd")),
        ("/more", json!(true)),
        ("/frames/0/bytes", json!(0)),
        ("/frames/0/stream", json!("unknown")),
    ] {
        let mut output = Output::default();
        let mut invalid = page(0, "terminal", b"seven77");
        *invalid.pointer_mut(key).unwrap() = value;
        assert!(output.append(&invalid, "terminal", "A").is_none());
        assert_eq!(output.cursor, 0);
        assert!(output.text.is_empty());
    }
    let mut output = Output::default();
    let mut invalid = page(0, "terminal", b"first");
    invalid["frames"]
        .as_array_mut()
        .unwrap()
        .push(page(9, "terminal", b"last")["frames"][0].clone());
    assert!(output.append(&invalid, "terminal", "A").is_none());
    assert!(output.text.is_empty());
}

#[test]
fn output_is_bounded_at_character_boundaries_and_separate_streams_decode_independently() {
    let mut output = Output::tail(PAGE + 31);
    assert_eq!(output.cursor, 31);
    let data = "中".repeat((PAGE / 3) as usize);
    for _ in 0..5 {
        let msg = page(output.cursor, "terminal", data.as_bytes());
        assert!(output.append(&msg, "terminal", "A").is_some());
    }
    assert!(output.clipped && output.text.len() <= KEEP);
    assert!(!output.text.contains('�'));
    assert!(
        output
            .append(&page(output.cursor, "stdout", &[0xc3]), "terminal", "A")
            .is_some()
    );
    assert!(
        output
            .append(&page(output.cursor, "stderr", b"log"), "terminal", "A")
            .is_some()
    );
    assert!(
        output
            .append(&page(output.cursor, "stdout", &[0xa9]), "terminal", "A")
            .is_some()
    );
    assert!(output.text.ends_with("logé"));
}
