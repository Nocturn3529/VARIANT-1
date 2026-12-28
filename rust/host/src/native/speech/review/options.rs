// The ordinary dictation and playback read stays path-free. Only an explicit
// provider edit in the regular main window can read that provider's fields.
use super::{display, field, STALE};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Component, Path};

fn keys(cap: &str, id: &str) -> &'static [&'static str] {
    match (cap, id) {
        ("stt", "local") => &["model_file", "language"],
        ("stt", "xai") => &["language"],
        ("stt", "elevenlabs") => &["model", "language"],
        ("stt", "openai" | "groq" | "mistral" | "deepinfra") => &["model", "language", "base_url"],
        ("tts", "edge") => &["voice"],
        ("tts", "xai") => &["voice", "language"],
        ("tts", "piper") => &["model_path"],
        ("tts", "neutts") => &["model", "ref_audio", "ref_text", "device"],
        ("tts", "kittentts" | "elevenlabs") => &["voice", "model"],
        ("tts", "kokoro" | "openai" | "deepinfra" | "gemini" | "mistral" | "minimax") => {
            &["voice", "model", "base_url"]
        }
        _ => &[],
    }
}

fn path(raw: &str, extensions: &[&str]) -> bool {
    let path = Path::new(raw);
    raw.len() <= 4096
        && !raw.starts_with("//")
        && !raw.starts_with(r"\\")
        && path.is_absolute()
        && !path.components().any(|c| matches!(c, Component::ParentDir))
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            })
}

fn valid(cap: &str, id: &str, key: &str, s: &str) -> bool {
    if s.is_empty() {
        return key != "device";
    }
    if s.trim() != s || s.chars().any(|c| c.is_control() || matches!(c,'\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')) {
        return false;
    }
    match key {
        "model" => {
            s.len() <= 192
                && s.split('/').all(|segment| {
                    !matches!(segment, "" | "." | "..")
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
                })
                && (id != "gemini" || !s.contains('/'))
        }
        "model_file" => {
            s.ends_with(".bin")
                && s.len() <= 255
                && !s.starts_with('.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        }
        "voice" => !matches!(s, "." | "..") && display::label(s) == s,
        "language" => {
            s.len() <= 32
                && s.split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
        }
        "device" => matches!(s, "cpu" | "cuda" | "mps"),
        "model_path" => path(s, &["onnx"]),
        "ref_audio" => path(s, &["wav", "flac", "mp3", "m4a", "ogg"]),
        "ref_text" => path(s, &["txt"]),
        "base_url" => {
            let cfg = json!({(cap):{(id):{"base_url":s}}});
            s.len() <= 256
                && display::destination(cap, id, &cfg).as_deref() == Some(s)
                && reqwest::Url::parse(s).is_ok_and(|url| url.port() != Some(0))
        }
        _ => false,
    }
}

pub(super) fn offer(voice: &Value, cfg: &Value, target: &Value) -> Result<Value> {
    let cap = target["capability"].as_str().context(STALE)?;
    let id = target["provider"].as_str().context(STALE)?;
    let keys = keys(cap, id);
    ensure!(
        target.as_object().is_some_and(|o| o.len() == 2) && !keys.is_empty(),
        STALE
    );
    let row = voice[cap]["providers"]
        .as_array()
        .context(STALE)?
        .iter()
        .find(|p| p["id"] == id)
        .context(STALE)?;
    let mut fields = json!({});
    for &key in keys {
        let value = match key {
            "voice" => field(row, "voice"),
            "device" if field(&cfg[cap][id], key).is_empty() => "cpu",
            _ => field(&cfg[cap][id], key),
        };
        // Omit unsupported values from the display. A partial edit never
        // rewrites a hidden value or includes credentials and runtime paths.
        if valid(cap, id, key, value) {
            fields[key] = json!(value);
        }
    }
    Ok(json!({"capability":cap,"provider":id,"fields":fields}))
}

pub(super) fn validate(voice: &Value, editor: &Value, key: &str, value: &Value) -> Result<()> {
    let cap = field(editor, "capability");
    let id = field(editor, "provider");
    let changes = value["fields"].as_object().context(STALE)?;
    ensure!(
        key == format!("{cap}_options")
            && value.as_object().is_some_and(|o| o.len() == 2)
            && value["provider"] == id
            && !changes.is_empty(),
        STALE
    );
    for (field, new) in changes {
        let s = new.as_str().context(STALE)?;
        ensure!(
            keys(cap, id).contains(&field.as_str())
                && editor["fields"][field].is_string()
                && editor["fields"][field] != *new
                && valid(cap, id, field, s)
                && (field != "voice" || !s.is_empty()),
            STALE
        );
        if field == "base_url" && cap == "tts" && voice["tts"]["provider"] == id {
            ensure!(voice["tts"]["enabled"] == false, STALE);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::speech::{review::Review, tests::Fixture, SpeechHost, SpeechTarget};
    use std::sync::Arc;

    fn request(revision: &str, key: &str, id: &str, fields: Value) -> Value {
        json!({"type":"speech:settings:set","session_id":"chat","request_id":"save","approved":true,
             "expected_revision":revision,"key":key,"value":{"provider":id,"fields":fields}})
    }

    #[tokio::test]
    async fn editor_is_single_use_bound_to_exact_provider_and_separate_from_playback() -> Result<()>
    {
        let f = Fixture::new()?;
        f.save(&json!({"other":4,"voice":{"tts_provider":"openai",
            "tts":{"openai":{"voice_id":"old","keep":32},"piper":{"model_path":"private-path"}},
            "stt":{"openai":{"model":"transcribe"}}},
            "cloud":{"keys":{"service-tts-openai":f.seal("synthetic")?}}}))?;
        let service = f.available()?;
        let review = Review::new(service.runtime.clone(), service.host.clone());
        let owner = Arc::new(());
        let scope = Arc::downgrade(&owner);
        let target = json!({"provider":"openai","capability":"tts"});
        let issue = || review.issue_for("chat", "read", scope.clone(), true, None, Some(&target));
        let (plain, ordinary) = review.issue("chat", "read", scope.clone(), true)?;
        assert!(ordinary.get("editor").is_none() && !ordinary.to_string().contains("private-path"));
        assert!(review
            .apply(
                &request(&plain, "tts_options", "openai", json!({"voice":"new"})),
                &scope
            )
            .is_err());
        assert!(review
            .issue_for("chat", "read", scope.clone(), false, None, Some(&target))
            .is_err());
        let (revision, view) = issue()?;
        assert!(view.get("sample").is_none());
        assert_eq!(
            view["editor"]["fields"],
            json!({"voice":"old","model":"","base_url":""})
        );
        assert!(!view.to_string().contains("private-path"));
        let change = request(
            &revision,
            "tts_options",
            "openai",
            json!({"voice":"Custom 20","model":"tts-2"}),
        );
        review.apply(&change, &scope)?;
        assert!(review.apply(&change, &scope).is_err());
        let cfg = service.runtime.config();
        assert_eq!(
            cfg["tts"]["openai"],
            json!({"voice":"Custom 20","model":"tts-2","keep":32})
        );
        assert_eq!(cfg["stt"]["openai"]["model"], "transcribe");
        assert_eq!(issue()?.1["editor"]["fields"]["voice"], "Custom 20");
        for (key, provider, fields) in [
            ("stt_options", "openai", json!({"model":"new"})),
            ("tts_options", "kokoro", json!({"model":"new"})),
            ("tts_options", "openai", json!({"secret":"test"})),
            (
                "tts_options",
                "openai",
                json!({"language":"auto","model":"changed"}),
            ),
            ("tts_options", "openai", json!({"voice":"a?b"})),
            (
                "tts_options",
                "openai",
                json!({"base_url":"https://example.invalid/v1"}),
            ),
            (
                "tts_options",
                "openai",
                json!({"base_url":"http://127.0.0.1/v1?key=private"}),
            ),
        ] {
            let (rev, _) = issue()?;
            let msg = request(&rev, key, provider, fields);
            assert!(review.apply(&msg, &scope).is_err());
            assert_eq!(service.runtime.config(), cfg);
        }
        let (rev, _) = issue()?;
        let base = "http://127.0.0.1:8181/v1";
        review.apply(
            &request(&rev, "tts_options", "openai", json!({"base_url":base})),
            &scope,
        )?;
        let changed = SpeechTarget::new("tts", "openai", &service.runtime.config())?;
        assert_eq!(changed.requested_base, base);
        assert!(!service.host.configured(&changed));
        let (rev, view) = issue()?;
        assert_eq!(view["editor"]["fields"]["base_url"], base);
        assert_eq!(view["tts"]["available"], false);
        drop(owner);
        assert!(review
            .apply(
                &request(&rev, "tts_options", "openai", json!({"voice":"late"})),
                &scope
            )
            .is_err());
        service.shutdown().await
    }

    #[test]
    fn unsupported_saved_value_cannot_be_replaced_through_an_omitted_field() -> Result<()> {
        let voice = json!({"tts":{"providers":[{"id":"openai","voice":"nova"}]}});
        let cfg = json!({"tts":{"openai":{"model":"private/path?unsupported"}}});
        let editor = offer(
            &voice,
            &cfg,
            &json!({"capability":"tts","provider":"openai"}),
        )?;
        assert!(editor["fields"].get("model").is_none());
        let change = |fields: Value| {
            validate(
                &voice,
                &editor,
                "tts_options",
                &json!({"provider":"openai","fields":fields}),
            )
        };
        change(json!({"voice":"coral"}))?;
        assert!(change(json!({"voice":"coral","model":"tts-1"})).is_err());
        Ok(())
    }

    #[test]
    fn local_files_language_devices_and_fixed_services_have_distinct_controls() -> Result<()> {
        let root = tempfile::tempdir()?;
        let speaker = json!({"tts":{"providers":[{"id":"neutts"},{"id":"xai"},{"id":"piper"},{"id":"kokoro"}],
            "provider":"kokoro","enabled":true},"stt":{"providers":[{"id":"local"}]}});
        let check = |cap: &str, id: &str, fields: Value| -> Result<()> {
            let target = json!({"capability":cap,"provider":id});
            let editor = offer(&speaker, &json!({}), &target)?;
            validate(
                &speaker,
                &editor,
                &format!("{cap}_options"),
                &json!({"provider":id,"fields":fields}),
            )
        };
        check(
            "tts",
            "neutts",
            json!({"device":"mps","ref_audio":root.path().join("ref.wav"),"ref_text":root.path().join("ref.txt")}),
        )?;
        check(
            "tts",
            "piper",
            json!({"model_path":root.path().join("voice.onnx")}),
        )?;
        check(
            "stt",
            "local",
            json!({"model_file":"my-model.bin","language":"en-GB"}),
        )?;
        check("tts", "xai", json!({"voice":"custom","language":"fr"}))?;
        assert!(check("tts", "xai", json!({"base_url":"http://127.0.0.1"})).is_err());
        assert!(check("tts", "neutts", json!({"device":"gpu0"})).is_err());
        assert!(check("tts", "neutts", json!({"ref_text":"read this text"})).is_err());
        assert!(check("tts", "piper", json!({"model_path":"../bad.onnx"})).is_err());
        assert!(check("stt", "local", json!({"model_file":"../escape.bin"})).is_err());
        assert!(check("stt", "local", json!({"language":"en\nsecret"})).is_err());
        assert!(check(
            "tts",
            "kokoro",
            json!({"base_url":"http://127.0.0.1:8880/v1"})
        )
        .is_err());
        Ok(())
    }
}
