use anyhow::{ensure, Context, Result};
use serde_json::Value;

fn printable(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn key(data: &str) -> bool {
    if data.chars().all(printable) {
        return true;
    }
    match data.as_bytes() {
        [1..=31 | 127] => true,
        [27, b'O', b'A'..=b'D' | b'H' | b'F' | b'P'..=b'S'] => true,
        [27, b'[', b'A'..=b'D' | b'H' | b'F' | b'Z'] => true,
        [27, b'[', b'1', b';', b'2'..=b'8', b'A'..=b'D' | b'H' | b'F' | b'P'..=b'S'] => true,
        [27, b'[', body @ .., b'~'] => {
            let key = match body {
                [key @ .., b';', b'2'..=b'8'] => key,
                _ => body,
            };
            matches!(
                key,
                b"2" | b"3"
                    | b"5"
                    | b"6"
                    | b"15"
                    | b"17"
                    | b"18"
                    | b"19"
                    | b"20"
                    | b"21"
                    | b"23"
                    | b"24"
            )
        }
        _ => false,
    }
}

pub(super) fn validate(message: &Value, record: &Value, chat: &str, request: &str) -> Result<()> {
    let data = message["data"].as_str().context("write requires data")?;
    ensure!(
        message["request_id"] == request
            && (1..=128).contains(&request.len())
            && request.bytes().all(|b| b.is_ascii_graphic())
            && message["chat_id"] == chat
            && message["terminal_id"] == record["id"]
            && record["owner"]["kind"] == "chat"
            && record["owner"]["id"] == chat
            && record["owner"]["scope"]["chat_id"] == chat
            && record["state"] == "running"
            && record["capabilities"]["true_pty"] == true
            && matches!(record["transport"].as_str(), Some("posix_pty" | "conpty")),
        "terminal input requires a running PTY owned by this chat"
    );
    let fields = message.as_object().context("expected command")?.len();
    let valid = match message["input_mode"].as_str() {
        Some("keys") => fields == 8 && !data.is_empty() && data.len() <= 16384 && key(data),
        Some("paste" | "bracketed_paste") => {
            let body = if message["input_mode"] == "bracketed_paste" {
                data.strip_prefix("\x1b[200~")
                    .and_then(|s| s.strip_suffix("\x1b[201~"))
            } else {
                Some(data)
            };
            fields == 9
                && message["approved"] == true
                && body.is_some_and(|s| {
                    !s.is_empty()
                        && s.len() <= 16384
                        && s.chars().all(|c| printable(c) || matches!(c, '\r' | '\t'))
                })
        }
        _ => false,
    };
    ensure!(valid, "invalid terminal keys or unapproved paste");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_key_sequences_but_no_in_band_commands_or_mixed_control_text() {
        for input in [
            "A東京",
            "\u{7f}",
            "\x03",
            "\r",
            "\x1b",
            "\x1bOD",
            "\x1b[1;5C",
            "\x1b[24~",
            "\x1b[5;2~",
        ] {
            assert!(key(input), "{input:?}");
        }
        for input in [
            "a\r",
            "b\t",
            "\x00",
            "\x1b]52;payload\x07",
            "\x1b[200~",
            "\x1b[123;2~",
            "\x1b[6n",
            "a\u{202e}b",
        ] {
            assert!(!key(input), "{input:?}");
        }
    }

    #[test]
    fn requires_exact_chat_pty_and_approved_clean_paste() {
        let record = json!({"id":"mine","transport":"conpty","state":"running","owner":{"kind":"chat","id":"A","scope":{"chat_id":"A"}},"capabilities":{"true_pty":true}});
        let msg = json!({"type":"terminal:write","input_mode":"bracketed_paste","chat_id":"A","request_id":"id","terminal_id":"mine","data":"\x1b[200~line\rnext\tfield\x1b[201~","approved":true,"expected_pid":23,"expected_revision":1});
        assert!(validate(&msg, &record, "A", "id").is_ok());
        for (name, bad) in [
            ("request_id", json!(" id")),
            ("chat_id", json!(" A")),
            ("terminal_id", json!(" mine")),
            ("data_base64", json!("WA==")),
            ("approved", json!(false)),
            ("input_mode", json!("keys")),
            ("data", json!("\x1b[200~a\x1b[201~b\x1b[201~")),
            ("data", json!("no markers")),
            (
                "data",
                json!(format!("\x1b[200~{}\x1b[201~", "a".repeat(16385))),
            ),
        ] {
            let mut changed = msg.clone();
            changed[name] = bad;
            assert!(validate(&changed, &record, "A", "id").is_err(), "{name}");
        }
        for (pointer, bad) in [
            ("/owner/id", json!("B")),
            ("/owner/kind", json!("execution")),
            ("/owner/scope/chat_id", json!("B")),
            ("/capabilities/true_pty", json!(false)),
            ("/transport", json!("pipe")),
            ("/state", json!("exited")),
        ] {
            let mut changed = record.clone();
            *changed.pointer_mut(pointer).unwrap() = bad;
            assert!(validate(&msg, &changed, "A", "id").is_err(), "{pointer}");
        }
    }
}
