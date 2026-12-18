use serde_json::{json, Value};
use std::io::{BufReader, ErrorKind};
use variant1_kernel_supervisor::repl::{
    parse_frame, read_frame,
    Direction::{Event, Request},
    DEFAULT_MAX_FRAME_BYTES as LIMIT,
};

fn line(kind: &str, id: &str) -> Vec<u8> {
    let mut data = serde_json::to_vec(&json!({
        "schema": "variant1.repl-protocol.v1", "type": kind, "id": id
    }))
    .unwrap();
    data.push(b'\n');
    data
}

fn with_payload(value: &str) -> Vec<u8> {
    let mut data = line("result", "cell-1");
    data.truncate(data.len() - 2);
    data.extend_from_slice(b",\"data\":");
    data.extend_from_slice(value.as_bytes());
    data.extend_from_slice(b"}\n");
    data
}

#[test]
fn shared_wire_examples_match_python_in_both_directions() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../backend/tests/fixtures/kernel_protocol.json"
    ))
    .unwrap();
    let mut buf = Vec::new();
    for case in fixtures["repl"].as_array().unwrap() {
        let wire = case["line"].as_str().unwrap().as_bytes();
        let mut reader = BufReader::with_capacity(3, wire);
        assert!(read_frame(&mut reader, &mut buf, LIMIT).unwrap());
        assert_eq!(buf, wire);
        let frame: Value = serde_json::from_slice(wire).unwrap();
        for (direction, role) in [(Request, "request"), (Event, "event")] {
            let parsed = parse_frame(&buf, direction, LIMIT);
            assert_eq!(
                parsed.is_ok(),
                case["accept"].as_array().unwrap().iter().any(|v| v == role),
                "{} as {role}",
                case["name"]
            );
            if let Ok(parsed) = parsed {
                assert_eq!(frame["type"], parsed.kind);
                assert_eq!(frame["id"], parsed.id);
            }
        }
    }
    for (name, encoded) in fixtures["malformed_hex"].as_object().unwrap() {
        let hex = encoded.as_str().unwrap();
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        for direction in [Request, Event] {
            assert!(parse_frame(&bytes, direction, LIMIT).is_err(), "{name}");
        }
    }
}

#[test]
fn byte_limit_excludes_newline_and_short_reads_preserve_frame_boundaries() {
    let mut full = line("done", "x");
    full.pop();
    full.resize(1024, b' ');
    full.push(b'\n');
    let next = line("stderr", "");
    let wire = [full.as_slice(), &next, b"partial"].concat();
    let mut reader = BufReader::with_capacity(7, wire.as_slice());
    let mut buf = Vec::new();
    assert!(read_frame(&mut reader, &mut buf, 1).unwrap());
    assert_eq!(buf, full);
    parse_frame(&buf, Event, 1).unwrap();
    assert!(read_frame(&mut reader, &mut buf, 1024).unwrap());
    assert_eq!(buf, next);
    assert_eq!(
        read_frame(&mut reader, &mut buf, 1024).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert!(!read_frame(&mut reader, &mut buf, 1024).unwrap());
    assert!(buf.is_empty());
    full.insert(0, b' ');
    assert!(parse_frame(&full, Event, 1024).is_err());
    let mut no_newline = &[b'x'; 65536][..];
    assert!(read_frame(&mut no_newline, &mut buf, 1024).is_err());
    assert!(buf.len() <= 1025);
    assert!(no_newline.len() >= 65536 - 1025);
}

#[test]
fn idle_reader_releases_a_large_frame_before_waiting_again() {
    let large = with_payload(&format!("\"{}\"", "🌏".repeat(262144)));
    let mut reader = BufReader::new(large.as_slice());
    let mut buf = Vec::new();
    assert!(read_frame(&mut reader, &mut buf, LIMIT).unwrap());
    assert_eq!(buf, large);
    parse_frame(&buf, Event, LIMIT).unwrap();
    assert!(buf.capacity() > 1024 * 1024);
    assert!(!read_frame(&mut reader, &mut buf, LIMIT).unwrap());
    assert!(buf.capacity() <= 1024 * 1024);
}

#[test]
fn id_alphabet_and_background_events() {
    let id = "aZ9.-_:".to_owned() + &"x".repeat(153);
    assert_eq!(
        parse_frame(&line("mount", &id), Request, LIMIT).unwrap().id,
        id
    );
    for bad in [id + "x", "Ω".to_owned(), "x\n".to_owned(), "a/b".to_owned()] {
        assert!(parse_frame(&line("stderr", &bad), Event, LIMIT).is_err());
    }
    for kind in ["stdout", "stderr", "diagnostic"] {
        for id in ["", "x"] {
            parse_frame(&line(kind, id), Event, LIMIT).unwrap();
        }
    }
    for kind in [
        "capsule_capture",
        "capsule_inspect",
        "capsule_restore",
        "list_names",
    ] {
        parse_frame(&line(kind, "x"), Request, LIMIT).unwrap();
        assert!(parse_frame(&line(kind, "x"), Event, LIMIT).is_err());
    }
    for kind in [
        "display",
        "update_display",
        "clear_output",
        "namespace_delta",
        "execution_control",
        "error",
    ] {
        parse_frame(&line(kind, "x"), Event, LIMIT).unwrap();
        assert!(parse_frame(&line(kind, ""), Event, LIMIT).is_err());
        assert!(parse_frame(&line(kind, "x"), Request, LIMIT).is_err());
    }
}

#[test]
fn strict_json_even_in_skipped_fields() {
    for bad in [
        "NaN",
        "Infinity",
        "-Infinity",
        "1e9999",
        "[-1E+309]",
        r#"{"a":1e309}"#,
        "true,",
        "[1,]",
    ] {
        assert!(
            parse_frame(&with_payload(bad), Event, LIMIT).is_err(),
            "{bad}"
        );
    }
    let mut bad_utf8 = with_payload("\"x\"");
    let size = bad_utf8.len();
    bad_utf8[size - 4] = 0xff;
    assert!(parse_frame(&bad_utf8, Event, LIMIT).is_err());
    assert!(parse_frame(&with_payload("\nnull"), Event, LIMIT).is_err());
    assert!(parse_frame(
        b"[\"variant1.repl-protocol.v1\",\"done\",\"x\"]\n",
        Event,
        LIMIT
    )
    .is_err());
    let escaped = serde_json::to_string(&r#"\"} 1e309 [\u0022"#.repeat(512)).unwrap();
    parse_frame(&with_payload(&escaped), Event, LIMIT).unwrap();
    let finite = format!("[{},1e-9999,1.79e308,-0.0]", "9".repeat(1000));
    parse_frame(&with_payload(&finite), Event, LIMIT).unwrap();
}

#[test]
fn depth_counts_the_root_at_zero() {
    let nested = |n, leaf| with_payload(&format!("{}{}{}", "[".repeat(n), leaf, "]".repeat(n)));
    parse_frame(&nested(127, "0"), Event, LIMIT).unwrap();
    parse_frame(&nested(127, "{}"), Event, LIMIT).unwrap();
    assert!(parse_frame(&nested(128, "0"), Event, LIMIT).is_err());
    assert!(parse_frame(&nested(10000, ""), Event, LIMIT).is_err());
}
