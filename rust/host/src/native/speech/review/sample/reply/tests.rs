use super::*;
use crate::native::speech::{marked_reply, tests::Fixture};
use variant1_host::sessions::SessionStore;
use variant1_runtime::speech::Audio;

const READ_ID: &str = "abcdefff-3210-49a4-8ef0-123456789012";
const PLAY_ID: &str = "abcdefff-3210-49a4-8ef0-123456789013";
fn command() -> Value {
    json!({"type":READ,"session_id":"chat","node_id":"saved",
        "request_id":READ_ID,"text_sha256":"ab".repeat(32)})
}

fn approve(revision: &str, voice: &Value) -> Value {
    let mut msg = command();
    msg["type"] = "speech:reply".into();
    msg["request_id"] = PLAY_ID.into();
    msg["approved"] = true.into();
    msg["expected_revision"] = revision.into();
    msg["choice"] = voice["sample"].clone();
    let fields = msg["choice"].as_object_mut().unwrap();
    fields.remove("schema");
    fields.remove("text");
    msg
}

#[test]
fn only_exact_fields_and_ids_are_eligible_for_reply_review() {
    let read = command();
    assert!(identity(&read, "chat").is_ok());
    assert!(identity(&read, "elsewhere").is_err());
    for (key, val) in [
        ("session_id", " chat"),
        ("node_id", " saved"),
        ("node_id", ""),
        ("node_id", "s\naved"),
        ("request_id", &format!("{READ_ID} ")),
        ("request_id", &PLAY_ID.to_uppercase()),
        ("text_sha256", &"AB".repeat(32)),
        ("text_sha256", &format!(" {}", "ab".repeat(32))),
        ("type", "speech:reply:review "),
        ("text", "override"),
        ("expected_revision", ""),
    ] {
        let mut bad = read.clone();
        bad[key] = val.into();
        assert!(identity(&bad, "chat").is_err(), "{key}");
    }
    for mark in [
        "node_id",
        "choice",
        "text_sha256",
        "approved",
        "expected_revision",
    ] {
        assert!(marked_reply(&json!({"type":"tts:preview",(mark):null})));
    }
    assert!(!marked_reply(
        &json!({"type":"tts:preview","text":"example"})
    ));
}

#[test]
fn reply_lookup_binds_the_visible_saved_row_to_the_current_branch() -> Result<()> {
    ensure!(
        std::env::var_os("VARIANT1_CONVERSATION_DB").is_none(),
        "unsafe test root"
    );
    let root = tempfile::tempdir()?;
    let store = SessionStore::open(root.path())?;
    let head = store.create("Chat", "demo")?;
    let sid = &head.session_id;
    let text = " Voice 🦊\n**raw** ";
    store.append(
        &head,
        &[
            json!({"role":"user","text":"First"}),
            json!({"role":"assistant","text":text}),
            json!({"role":"user","text":"Next"}),
            json!({"role":"assistant","text":"好".repeat(12001)}),
        ],
    )?;
    let page = store.session_page(sid, false, None)?.unwrap();
    let node = |i: usize| page.session["messages"][i]["node_id"].as_str().unwrap();
    let exact = store.saved_assistant_text(sid, node(1))?;
    assert_eq!(exact, text);
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    assert!(check_text(exact.clone(), &digest).is_ok());
    assert!(check_text(text.trim().to_owned(), &digest).is_err());
    for id in [node(0), node(3), "missing"] {
        assert!(store.saved_assistant_text(sid, id).is_err());
    }
    let other = store.create("Other", "new")?;
    assert!(store
        .saved_assistant_text(&other.session_id, node(1))
        .is_err());
    Ok(())
}

#[tokio::test]
async fn reviewed_reply_requires_one_unchanged_voice_message_revision_and_owner() -> Result<()> {
    let fixture = Fixture::new()?;
    let settings = json!({"voice":{"tts_provider":"openai"},
            "cloud":{"keys":{"service-tts-openai":fixture.seal("synthetic-service-key")?}}});
    fixture.save(&settings)?;
    let service = fixture.available()?;
    let (sender, _inbox) = tokio::sync::mpsc::channel(1);
    let peer = service.session(sender);
    let review = &peer.0.review;
    let owner = Arc::new(());
    let scope = Arc::downgrade(&owner);
    let id = identity(&command(), "chat")?;
    let issue = || -> Result<Value> {
        let (revision, voice) =
            review.issue_for("chat", READ_ID, scope.clone(), true, Some(id.clone()), None)?;
        Ok(approve(&revision, &voice))
    };
    let decision = |msg: &Value| review.reply_decision(msg, &scope, &identity(msg, "chat")?);
    let approved = issue()?;
    let ticket = decision(&approved)?;
    assert!(decision(&approved).is_err());
    let (stop, _) = oneshot::channel();
    let active = Playback {
        request: PLAY_ID.into(),
        ticket: Arc::new(ticket),
        _stop: stop,
    };
    let mut cancel = approved.clone();
    cancel["type"] = CANCEL.into();
    cancel.as_object_mut().unwrap().remove("approved");
    cancel.as_object_mut().unwrap().remove("choice");
    assert!(identity(&cancel, "chat").is_ok() && active.matches(&cancel));
    for key in [
        "session_id",
        "node_id",
        "request_id",
        "expected_revision",
        "text_sha256",
        "type",
    ] {
        let mut bad = cancel.clone();
        bad[key] = "other".into();
        assert!(!active.matches(&bad));
    }
    for (key, value) in [
        ("approved", json!(false)),
        ("request_id", json!(READ_ID)),
        ("node_id", json!("other")),
        ("text_sha256", json!("00".repeat(32))),
        ("expected_revision", json!("11".repeat(32))),
        ("choice", json!({})),
        ("text", json!("override")),
    ] {
        let mut msg = issue()?;
        msg[key] = value;
        assert!(decision(&msg).is_err(), "{key}");
    }
    for key in ["voice", "provider", "destination", "speed", "credential"] {
        let mut msg = issue()?;
        msg["choice"][key] = Value::Null;
        assert!(decision(&msg).is_err());
    }
    let (revision, voice) = review.issue("chat", READ_ID, scope.clone(), true)?;
    assert!(decision(&approve(&revision, &voice)).is_err());
    let wrong = Arc::new(());
    assert!(review
        .reply_decision(&issue()?, &Arc::downgrade(&wrong), &id)
        .is_err());
    let msg = issue()?;
    let mut changed = settings.clone();
    changed["voice"]["tts_provider"] = "piper".into();
    fixture.save(&changed)?;
    let ticket = decision(&msg)?;
    assert!(review
        .speech
        .inspect_config(|c| review.confirm(c, &ticket))
        .is_err());
    fixture.save(&settings)?;
    let pending = issue()?;
    drop(owner);
    assert!(decision(&pending).is_err());
    service.shutdown().await
}

#[test]
fn reply_audio_is_bounded_before_base64_to_fit_a_single_transport_frame() -> Result<()> {
    use super::super::{audio_receipt, LIMIT, REPLY_LIMIT};
    let audio = |size| {
        let mut data = vec![0; size];
        data[..12].copy_from_slice(b"RIFFmockWAVE");
        Audio {
            mime_type: "audio/wav",
            data,
        }
    };
    let mut msg = command();
    msg["type"] = "speech:reply".into();
    msg["expected_revision"] = "ab".repeat(32).into();
    assert_eq!(REPLY_LIMIT, 11 << 20);
    let ready = audio_receipt(&msg, audio(REPLY_LIMIT))?;
    assert_eq!(ready["status"], "ready");
    assert!(serde_json::to_vec(&ready)?.len() < (16 << 20));
    let refusal = audio_receipt(&msg, audio(REPLY_LIMIT + 1))?;
    assert_eq!(refusal["ok"], false);
    assert_eq!(refusal["status"], "too_large");
    assert!(refusal.get("audio").is_none() && refusal.get("mime_type").is_none());
    assert_eq!(refusal.as_object().unwrap().len(), 8);
    assert!(serde_json::to_vec(&refusal)?.len() < 1024);
    msg["type"] = "speech:sample".into();
    assert_eq!(LIMIT, 4 << 20);
    assert!(audio_receipt(&msg, audio(LIMIT + 1)).is_err());
    Ok(())
}

#[test]
fn reply_audio_is_correlated_and_never_echoes_body_or_choice() -> Result<()> {
    let mut msg = command();
    msg["type"] = "speech:reply".into();
    msg["expected_revision"] = "ab".repeat(32).into();
    msg["choice"] = json!({"private":"never"});
    let result = super::super::audio_receipt(
        &msg,
        Audio {
            mime_type: "audio/wav",
            data: b"RIFFmockWAVE".to_vec(),
        },
    )?;
    assert_eq!(result["type"], "speech:reply:result");
    assert_eq!(result["status"], "ready");
    assert_eq!(result.as_object().unwrap().len(), 10);
    for key in [
        "node_id",
        "text_sha256",
        "session_id",
        "request_id",
        "expected_revision",
    ] {
        assert_eq!(result[key], msg[key]);
    }
    assert!(result.get("choice").is_none());
    assert!(super::super::audio_receipt(
        &msg,
        Audio {
            mime_type: "audio/mpeg",
            data: vec![0]
        }
    )
    .is_err());
    Ok(())
}
