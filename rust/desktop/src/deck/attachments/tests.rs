use super::*;

use serde_json::json;

fn ready() -> Deck {
    let mut deck = Deck::default();
    deck.recovery.native = true;
    deck.online(1);
    deck.ingest(json!({"type":"chat:sessions","active_id":"a","items":[{"id":"a"},{"id":"b"}]}));
    deck.ingest(session("a"));
    assert!(deck.can_attach());
    deck
}

fn session(id: &str) -> Value {
    json!({"type":"chat:session","inline_attachments":true,"session":{"id":id,"messages":[],"runtime":{"active_run_id":""}}})
}

fn file(name: &str, text: &str) -> File {
    File::from_bytes(name, text.as_bytes().to_vec()).unwrap()
}

fn pair() -> Vec<File> {
    let image=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    vec![
        file("Notes 東京.txt", "Private fixture data\n"),
        File::from_bytes("pixel.png", image).unwrap(),
    ]
}

#[test]
fn snapshots_are_bound_to_one_message_and_only_metadata_survives() {
    let mut deck = ready();
    deck.chats.get_mut("a").unwrap().files.add(pair()).unwrap();
    let cmd = deck.submit().unwrap();
    assert!(deck.submit().is_none() && !deck.can_attach());
    assert_eq!(cmd["text"], "");
    let parts = cmd["attachments"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert!(
        parts
            .iter()
            .all(|p| p["inline_only"] == true && p.get("path").is_none())
    );
    assert_eq!(
        parts[0],
        json!({"kind":"text","name":"Notes 東京.txt","text":"Private fixture data\n","inline_only":true})
    );
    assert!(
        parts[1]["mime"] == "image/png" && parts[1]["data"].as_str().unwrap().starts_with("iVBOR")
    );
    let mut start = json!({"type":"start","run_id":"r","admission_id":"m","session_id":"a","ticket_id":"foreign"});
    deck.ingest(start.clone());
    assert_eq!(
        deck.current()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .files
            .items()
            .len(),
        2
    );
    start["ticket_id"] = cmd["ticket_id"].clone();
    deck.ingest(start);
    let pending = deck.current().unwrap().pending.as_ref().unwrap();
    assert!(pending.files.is_empty());
    assert_eq!(pending.chips.len(), 2);
    deck.ingest(json!({"type":"done","session_id":"a","run_id":"r","admission_id":"m","ticket_id":cmd["ticket_id"],"text":"ok"}));
    let chat = deck.current().unwrap();
    assert!(chat.files.is_empty());
    assert_eq!(chat.lines[0].chips.len(), 2);
    assert_eq!(chat.lines[0].chips[0].name, "Notes 東京.txt");
    assert!(chat.lines[1].chips.is_empty());
    let mut fresh = session("a");
    fresh["session"]["messages"] = json!([{"role":"user","text":"labels","attachments":parts},{"role":"assistant","text":"ok","attachments":parts}]);
    deck.ingest(fresh);
    let chat = deck.current().unwrap();
    assert_eq!(chat.lines[0].chips.len(), 2);
    assert!(chat.lines[1].chips.is_empty() && chat.files.is_empty());
    deck.chats.get_mut("a").unwrap().draft = "followup".into();
    assert!(deck.submit().unwrap().get("attachments").is_none());
}

#[test]
fn rejected_messages_restore_the_reviewed_draft_without_silent_resubmission() {
    let mut deck = ready();
    let chat = deck.chats.get_mut("a").unwrap();
    chat.files.add(pair()).unwrap();
    chat.draft = "Read this".to_string();
    let cmd = deck.submit().unwrap();
    deck.failed_send(&cmd);
    assert_eq!(deck.current().unwrap().files.items().len(), 2);
    let retry = deck.submit().unwrap();
    assert_ne!(cmd["ticket_id"], retry["ticket_id"]);
    let replies=deck.ingest(json!({"type":"chat:rejected","session_id":"a","error":"attachment_preparation_failed","ticket_id":retry["ticket_id"]}));
    assert!(!replies.iter().any(|v| v["type"] == "chat"));
    let chat = deck.current().unwrap();
    assert_eq!(chat.draft, "Read this");
    assert_eq!(chat.files.items().len(), 2);
    let last = deck.submit().unwrap();
    deck.chats.get_mut("a").unwrap().draft = "A new, unrelated draft".into();
    deck.failed_send(&last);
    assert!(deck.current().unwrap().files.is_empty());
    let chat = deck.chats.get_mut("a").unwrap();
    assert_eq!(chat.draft, "A new, unrelated draft");
    assert_eq!(chat.rejected.first().unwrap().text, "Read this");
    assert_eq!(chat.rejected.first().unwrap().files.items().len(), 2);
    chat.resolve_held(true);
    assert!(chat.files.is_empty(), "explicit review required");
    chat.rejected.reviewing = true;
    chat.resolve_held(true);
    assert_eq!(chat.files.items().len(), 2);
    assert_eq!(chat.draft, "Read this");
    assert!(chat.pending.is_none());
    let saved = chat.rejected.first().unwrap();
    assert_eq!(saved.text, "A new, unrelated draft");
    assert!(saved.files.is_empty());
    chat.rejected.reviewing = true;
    chat.resolve_held(true);
    assert!(chat.files.is_empty());
    assert_eq!(chat.draft, "A new, unrelated draft");
    chat.rejected.reviewing = true;
    chat.resolve_held(false);
    assert!(!chat.has_rejected());
    assert!(chat.pending.is_none());
}

#[test]
fn held_attachments_do_not_cross_chats_or_automatically_send_after_reconnection() {
    let mut deck = ready();
    let chat = deck.chats.get_mut("a").unwrap();
    chat.files.add(pair()).unwrap();
    chat.draft = "Original".into();
    let sent = deck.submit().unwrap();
    deck.chats.get_mut("a").unwrap().draft = "Next".into();
    let replies =
        deck.ingest(json!({"type":"chat:rejected","session_id":"a","ticket_id":sent["ticket_id"]}));
    assert!(replies.iter().all(|r| r["type"] != "chat"));
    deck.offline();
    assert!(deck.chats["a"].has_rejected());
    assert!(!deck.chats.entry("b".into()).or_default().has_rejected());
    let mut detached = Chat::default();
    detached.take_rejected(deck.chats.get_mut("a").unwrap());
    assert!(!deck.chats["a"].has_rejected());
    assert_eq!(detached.rejected.first().unwrap().files.items().len(), 2);
    assert!(!detached.rejected.reviewing);
    assert!(detached.pending.is_none());
}

#[test]
fn session_switch_offline_and_local_commands_do_not_leak_files() {
    let mut deck = ready();
    let chat = deck.chats.get_mut("a").unwrap();
    chat.files.add(pair()).unwrap();
    for cmd in ["/system-status", " /remember extra"] {
        deck.chats.get_mut("a").unwrap().draft = cmd.into();
        assert!(deck.submit().is_none());
    }
    let nav = deck.navigate(Some("b")).unwrap();
    let mut next = session("b");
    next["navigation"] = json!({"request_id":nav["request_id"],"effective_id":"b"});
    deck.ingest(next);
    assert_eq!(deck.active, "b");
    assert!(deck.current().unwrap().files.is_empty());
    assert_eq!(deck.chats["a"].files.items().len(), 2);
    deck.offline();
    assert!(!deck.chats["a"].inline_attachments);
    deck.online(2);
    let mut old = session("a");
    old.as_object_mut().unwrap().remove("inline_attachments");
    deck.active = "a".into();
    deck.ingest(old);
    assert!(!deck.can_attach());
    deck.chats.get_mut("a").unwrap().draft = "Check".into();
    assert!(deck.submit().is_none());
    deck.recovery.native = false;
    deck.ingest(session("a"));
    assert!(!deck.can_attach());
}

#[test]
fn one_bad_selection_leaves_previous_files_unchanged() {
    let mut files = Files::default();
    files.add(pair()).unwrap();
    assert!(
        files
            .add(vec![file("extra", "ok"), file("Pixel.PNG", "conflict")])
            .is_err()
    );
    assert_eq!(files.items().len(), 2);
    files.remove(1);
    let batch = (0..8).map(|n| file(&format!("f{n}"), "example")).collect();
    assert!(files.add(batch).is_err());
    let images = (0..5)
        .map(|n| {
            let mut f = pair().pop().unwrap();
            f.chip.name = format!("{n}.png");
            f
        })
        .collect();
    assert!(files.add(images).is_err());
    assert!(files.add(vec![file("long", &"a".repeat(99_990))]).is_err());
    assert_eq!(files.items().len(), 1);
    for name in [
        "",
        " data",
        "bad/name",
        "../notes",
        "x\\y",
        "a\nb",
        "dATa:secret",
        "name\u{202e}hidden",
    ] {
        assert!(File::from_bytes(name, b"Text".to_vec()).is_err());
    }
    for bytes in [
        vec![],
        vec![0, 0],
        vec![0xff, 0x99],
        b"\x89PNG\r\n\x1a\n".to_vec(),
        vec![b'a'; MAX_BYTES + 1],
    ] {
        assert!(File::from_bytes("bad", bytes).is_err());
    }
}

#[test]
fn serialized_limit_includes_escaped_text_and_the_ticket() {
    let mut deck = ready();
    let chat = deck.chats.get_mut("a").unwrap();
    chat.files.add(pair()).unwrap();
    chat.draft = "\u{1}".repeat(2_800_000);
    assert!(deck.submit().is_none());
    let chat = deck.current().unwrap();
    assert_eq!(chat.files.items().len(), 2);
    assert!(chat.pending.is_none());
    assert_eq!(chat.notice, TOTAL);
}

#[test]
#[cfg(windows)]
fn windows_drop_uses_only_the_direct_bounded_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Notes 東京.txt");
    std::fs::write(&file, b"fixture").unwrap();
    assert_eq!(File::load(&file).unwrap().payload()["text"], "fixture");
    let nested = dir.path().join("folder");
    std::fs::create_dir(&nested).unwrap();
    for invalid in [
        nested.join("..").join("Notes 東京.txt"),
        dir.path().join("Notes 東京.txt:stream"),
        dir.path().join("Notes 東京.txt."),
        dir.path().join("Notes 東京.txt "),
    ] {
        assert!(File::load(&invalid).is_err());
    }
    let linked = dir.path().join("other.txt");
    std::fs::hard_link(&file, &linked).unwrap();
    assert!(File::load(&file).is_err());
    assert!(File::load(&linked).is_err());
    std::fs::remove_file(linked).unwrap();
    std::fs::File::create(&file)
        .unwrap()
        .set_len(MAX_BYTES as u64 + 1)
        .unwrap();
    assert!(File::load(&file).is_err());
}

#[test]
fn selected_file_is_read_once_and_only_its_label_goes_on_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("東京.md");
    std::fs::write(&path, b"initial").unwrap();
    let selected = File::load(&path).unwrap();
    std::fs::write(&path, b"later").unwrap();
    assert_eq!(selected.payload()["text"], "initial");
    assert_eq!(selected.payload()["name"], "東京.md");
    assert!(selected.payload().get("path").is_none());
    assert!(File::load(dir.path()).is_err());
    #[cfg(unix)]
    {
        let link = dir.path().join("alias");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(File::load(&link).is_err());
    }
}

#[test]
fn jpeg_bytes_have_their_own_mime_and_round_trip_exactly() {
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut encoded)
        .encode(&[12, 45, 90], 1, 1, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert!(File::from_bytes("bad.jpg", encoded[..8].to_vec()).is_err());
    let file = File::from_bytes("Sample.jpg", encoded.clone()).unwrap();
    let part = file.payload();
    assert_eq!(part["mime"], "image/jpeg");
    assert_eq!(
        STANDARD.decode(part["data"].as_str().unwrap()).unwrap(),
        encoded
    );
}
