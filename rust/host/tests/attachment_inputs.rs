use base64::{engine::general_purpose::STANDARD, Engine};
use image::GenericImageView;
use serde_json::{json, Value};
use variant1_host::sessions::SessionStore;

#[test]
fn saved_user_inputs_match_legacy_display_and_provider_payloads() {
    for key in [
        "VARIANT1_CONVERSATION_DB",
        "VARIANT1_AGENT_SNAPSHOT_DB",
        "VARIANT1_AGENT_SNAPSHOT_DIR",
    ] {
        assert!(std::env::var_os(key).is_none(), "unset {key}");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = SessionStore::open(&root).unwrap();
    let head = store.create("Attachments", "fixture").unwrap();
    let sid = &head.session_id;
    let cases: Vec<Value> = serde_json::from_str(
        &include_str!("fixtures/attachment_inputs.json").replace("{{OWNER}}", sid),
    )
    .unwrap();
    for (n, case) in cases.iter().enumerate() {
        let mut input = store
            .prepare_chat_input(&head, case["text"].as_str().unwrap(), &case["files"])
            .unwrap();
        input
            .add_tab_references(sid, &case["refs"], &case["inventory"])
            .unwrap();
        let display = &case["display"];
        assert_eq!(display["text"], input.display_text, "display {n}");
        let mut sizes = Vec::new();
        let text = if let Some(parts) = input.content.as_array() {
            for block in &parts[1..] {
                let data = block["image_url"]["url"].as_str().unwrap();
                let (mime, b64) = data
                    .strip_prefix("data:")
                    .unwrap()
                    .split_once(";base64,")
                    .unwrap();
                let bytes = STANDARD.decode(b64).unwrap();
                let (w, h) = image::load_from_memory(&bytes).unwrap().dimensions();
                sizes.push(json!([mime, w, h]));
            }
            &parts[0]["text"]
        } else {
            &input.content
        };
        assert_eq!(*text, case["model"], "provider prompt {n}");
        assert_eq!(json!(sizes), case["images"], "observations {n}");
        let mut files = Vec::new();
        let mut refs = Vec::new();
        for chip in input.attachments {
            if chip["kind"] == "browser_tab" {
                refs.push(json!({"tab_id":chip["tab_id"],"title":chip["title"],"url":chip["url"]}));
            } else {
                files.push(chip);
            }
        }
        assert_eq!(
            files,
            display["attachments"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "file labels {n}"
        );
        assert_eq!(
            refs,
            display["references"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "references {n}"
        );
    }
}
