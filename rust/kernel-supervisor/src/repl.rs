use serde::Deserialize;
use std::io::{self, BufRead, Read};

pub const DEFAULT_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_RETAINED_FRAME_BYTES: usize = 1024 * 1024;
const SCHEMA: &str = "variant1.repl-protocol.v1";
const MAX_REQUEST_ID_CHARS: usize = 160;
const MAX_JSON_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Request,
    Event,
}

#[derive(Debug)]
pub struct Frame {
    pub kind: String,
    pub id: String,
}

#[derive(Deserialize)]
struct Envelope {
    schema: String,
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn read_frame<R: BufRead>(reader: &mut R, buf: &mut Vec<u8>, limit: usize) -> io::Result<bool> {
    if buf.capacity() > MAX_RETAINED_FRAME_BYTES {
        *buf = Vec::new();
    } else {
        buf.clear();
    }
    let max_line = limit.max(1024).saturating_add(1);
    let count = reader.take(max_line as u64).read_until(b'\n', buf)?;
    if count == 0 {
        return Ok(false);
    }
    if !buf.ends_with(b"\n") {
        return Err(invalid("oversized or truncated REPL frame"));
    }
    Ok(true)
}

pub fn parse_frame(bytes: &[u8], direction: Direction, limit: usize) -> io::Result<Frame> {
    let body = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid("unterminated REPL frame"))?;
    if body.len() > limit.max(1024) {
        return Err(invalid("oversized REPL frame"));
    }
    let text = std::str::from_utf8(body).map_err(|_| invalid("invalid UTF-8 in REPL frame"))?;
    if !text.trim_start().starts_with('{') || body.contains(&b'\n') {
        return Err(invalid("expected one REPL object on one line"));
    }
    check_payload_limits(text)?;
    let envelope: Envelope =
        serde_json::from_str(text).map_err(|_| invalid("invalid JSON or REPL envelope"))?;
    if envelope.schema != SCHEMA {
        return Err(invalid("unsupported REPL schema"));
    }
    let id = envelope.id.unwrap_or_default();
    if id.len() > MAX_REQUEST_ID_CHARS
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        return Err(invalid("invalid REPL request id"));
    }
    let kind = envelope.kind;
    let allowed = match (direction, kind.as_str()) {
        (
            Direction::Request,
            "execute" | "interrupt" | "mount" | "capsule_capture" | "capsule_inspect"
            | "capsule_restore" | "list_names" | "shutdown",
        )
        | (
            Direction::Event,
            "result" | "display" | "update_display" | "clear_output" | "error" | "namespace_delta"
            | "execution_control" | "done",
        )
        | (_, "resource_snapshot") => !id.is_empty(),
        (Direction::Event, "ready") => id.is_empty(),
        (Direction::Event, "stdout" | "stderr" | "diagnostic") => true,
        _ => false,
    };
    if !allowed {
        return Err(invalid("invalid REPL frame direction, type or request id"));
    }
    Ok(Frame { kind, id })
}

fn check_payload_limits(text: &str) -> io::Result<()> {
    let bytes = text.as_bytes();
    let mut depth: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        match byte {
            b' ' | b'\t' | b'\r' | b',' | b':' => (),
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ if depth > MAX_JSON_DEPTH => return Err(invalid("REPL JSON nesting limit exceeded")),
            b'[' | b'{' => depth += 1,
            b'"' => {
                while i < bytes.len() {
                    i += 1;
                    match bytes[i - 1] {
                        b'"' => break,
                        b'\\' => i += 1,
                        _ => (),
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i - 1;
                while matches!(
                    bytes.get(i),
                    Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                ) {
                    i += 1;
                }
                let number = &text[start..i];
                if number.contains(['.', 'e', 'E'])
                    && !number.parse::<f64>().is_ok_and(f64::is_finite)
                {
                    return Err(invalid("non-finite REPL number"));
                }
            }
            _ => (),
        }
    }
    Ok(())
}
