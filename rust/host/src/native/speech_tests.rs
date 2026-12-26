use super::*;
use reqwest::Method;
use std::fs;
use tempfile::{tempdir, TempDir};

const SECRET: &str = "speech-synthetic-only";
const OTHER: &str = "shared-synthetic-only";
const BASE: &str = "http://127.0.0.1:30121/v1";

pub(super) struct Fixture {
    dir: TempDir,
    key: PathBuf,
    file: PathBuf,
    writer: Arc<Mutex<()>>,
}

impl Fixture {
    pub(super) fn new() -> Result<Self> {
        let dir = tempdir()?;
        let key = dir.path().join("key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&key)?
                .write_all(fernet::Fernet::generate_key().as_bytes())?;
        }
        #[cfg(windows)]
        fs::write(&key, "synthetic")?;
        let file = dir.path().join("config/llm_config.json");
        fs::create_dir(file.parent().unwrap())?;
        Ok(Self {
            dir,
            key,
            file,
            writer: Arc::default(),
        })
    }

    pub(super) fn seal(&self, key: &str) -> Result<String> {
        Ok(CredentialStore::open(&self.key)?
            .seal(key)?
            .encoded()
            .into())
    }

    pub(super) fn save(&self, settings: &Value) -> Result<()> {
        fs::write(&self.file, serde_json::to_vec(settings)?)?;
        Ok(())
    }
    fn read(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(&self.file)?)?)
    }

    fn open(&self, key: Option<PathBuf>) -> Result<SpeechRuntime> {
        SpeechRuntime::with_key(
            self.dir.path(),
            self.dir.path(),
            self.writer.clone(),
            std::path::Path::new(""),
            false,
            key,
        )
    }

    pub(super) fn available(&self) -> Result<SpeechRuntime> {
        self.open(Some(self.key.clone()))
    }
}

fn check(
    speech: &SpeechRuntime,
    capability: &str,
    provider: &str,
    url: &str,
    header: &str,
    key: Option<&str>,
) -> Result<()> {
    let target = SpeechTarget::new(capability, provider, &speech.runtime.config())?;
    let mut req = Request::new(Method::POST, reqwest::Url::parse(url)?);
    let result = speech.host.authorize(&target, &mut req);
    if let Some(key) = key {
        result?;
        assert!(req.headers()[header].is_sensitive());
        assert!(req.headers()[header] == key);
        assert!(!format!("{:?}", req.headers()).contains(key));
    } else {
        assert!(result.is_err());
        assert!(!req.headers().contains_key(header));
    }
    Ok(())
}

#[tokio::test]
async fn opt_in_store_only_and_no_source_python_during_packaged_startup() -> Result<()> {
    let f = Fixture::new()?;
    f.save(&json!({"voice":{"tts_provider":"openai"},"cloud":{"keys":{"service-tts-openai":f.seal(SECRET)?}}}))?;
    for key in [
        None,
        Some(PathBuf::from("invalid")),
        Some(f.dir.path().join("absent")),
    ] {
        let service = f.open(key)?;
        let state = service.state().await?;
        assert_eq!(state["tts"]["available"], false);
        assert!(!state["tts"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "piper"));
        assert!(service
            .runtime
            .set_credential("tts", "openai", Some(OTHER))
            .is_err());
        check(
            &service,
            "tts",
            "openai",
            "https://api.openai.com/v1/audio/speech",
            "authorization",
            None,
        )?;
        service.shutdown().await?;
    }
    let service = f.available()?;
    assert_eq!(service.state().await?["tts"]["available"], true);
    check(
        &service,
        "tts",
        "openai",
        "https://api.openai.com/v1/audio/speech",
        "authorization",
        Some("Bearer speech-synthetic-only"),
    )?;
    service.runtime.set_config(
        "tts_options",
        &json!({"provider":"openai","fields":{"base_url":BASE}}),
    )?;
    assert_eq!(service.state().await?["tts"]["available"], false);
    check(
        &service,
        "tts",
        "openai",
        &format!("{BASE}/audio/speech"),
        "authorization",
        None,
    )?;
    service.shutdown().await?;
    let mut legacy = f.read()?;
    legacy["cloud"]["provider_options"]["service-tts-openai"] = json!({"base_url":BASE});
    f.save(&legacy)?;
    let reopened = f.available()?;
    assert_eq!(reopened.state().await?["tts"]["available"], false);
    check(
        &reopened,
        "tts",
        "openai",
        &format!("{BASE}/audio/speech"),
        "authorization",
        None,
    )?;
    reopened.shutdown().await
}

#[tokio::test]
async fn bound_shared_service_precedence_scope_and_revocation() -> Result<()> {
    let f = Fixture::new()?;
    let mut data = json!({"voice":{"tts_provider":"openai","tts":{"openai":{"base_url":BASE}}},
        "cloud":{"keys":{"openai":f.seal(OTHER)?},"provider_options":{"openai":{"base_url":BASE}}}});
    f.save(&data)?;
    let s = f.available()?;
    let url = format!("{BASE}/audio/speech");
    check(
        &s,
        "tts",
        "openai",
        &url,
        "authorization",
        Some("Bearer shared-synthetic-only"),
    )?;
    check(
        &s,
        "tts",
        "openai",
        &format!("{BASE}x/audio/speech"),
        "authorization",
        None,
    )?;
    check(
        &s,
        "tts",
        "openai",
        "http://127.0.0.1:30122/v1/audio/speech",
        "authorization",
        None,
    )?;
    s.runtime.set_credential("tts", "openai", Some(SECRET))?;
    check(
        &s,
        "tts",
        "openai",
        &url,
        "authorization",
        Some("Bearer speech-synthetic-only"),
    )?;
    check(&s, "stt", "openai", &url, "authorization", None)?;
    let saved = f.read()?;
    assert_eq!(
        saved["cloud"]["credential_pools"]["service-tts-openai"][0]["base_url"],
        BASE
    );
    assert_eq!(saved["cloud"]["keys"], data["cloud"]["keys"]);
    assert_eq!(
        saved["cloud"]["credential_revisions"]["service-tts-openai"],
        1
    );
    assert!(!saved.to_string().contains(SECRET));
    s.runtime.set_credential("tts", "openai", None)?;
    assert_eq!(
        f.read()?["cloud"]["credential_revisions"]["service-tts-openai"],
        2
    );
    check(
        &s,
        "tts",
        "openai",
        &url,
        "authorization",
        Some("Bearer shared-synthetic-only"),
    )?;
    data["cloud"]["keys"]["openai"] = f.seal("rotated")?.into();
    f.save(&data)?;
    check(&s, "tts", "openai", &url, "authorization", None)?;
    s.refresh_credentials()?;
    check(
        &s,
        "tts",
        "openai",
        &url,
        "authorization",
        Some("Bearer rotated"),
    )?;
    let mut removed = data.clone();
    removed["cloud"]["keys"] = json!({});
    f.save(&removed)?;
    s.refresh_credentials()?;
    check(&s, "tts", "openai", &url, "authorization", None)?;
    s.shutdown().await?;
    data["cloud"]["provider_options"] = json!({});
    f.save(&data)?;
    let s = f.available()?;
    check(&s, "tts", "openai", &url, "authorization", None)?;
    s.shutdown().await
}

#[tokio::test]
async fn service_routes_own_their_headers_and_disallow_an_implicit_account_switch() -> Result<()> {
    let f = Fixture::new()?;
    let mut cfg = json!({"voice":{},"cloud":{"keys":{
        "service-tts-gemini":f.seal(SECRET)?,
        "service-stt-elevenlabs":f.seal(OTHER)?,
        "openai":f.seal(OTHER)?},
        "provider_options":{"openai":{"base_url":"https://api.openai.com/v1"}},
        "credential_pools":{"service-tts-openai":[{"id":"disabled","enabled":false,"secret":f.seal(SECRET)?}]}}});
    f.save(&cfg)?;
    let service = f.available()?;
    check(
        &service,
        "tts",
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/models/synthetic:generateContent",
        "x-goog-api-key",
        Some(SECRET),
    )?;
    check(
        &service,
        "stt",
        "elevenlabs",
        "https://api.elevenlabs.io/v1/speech-to-text",
        "xi-api-key",
        Some(OTHER),
    )?;
    check(
        &service,
        "tts",
        "openai",
        "https://api.openai.com/v1/audio/speech",
        "authorization",
        None,
    )?;
    cfg["cloud"]["credential_pools"]["service-tts-openai"] =
        json!([{"id":"wrong","secret":"plain:denied"}]);
    f.save(&cfg)?;
    let other = f.available()?;
    check(
        &other,
        "tts",
        "openai",
        "https://api.openai.com/v1/audio/speech",
        "authorization",
        None,
    )?;
    service.shutdown().await?;
    other.shutdown().await
}

#[tokio::test]
async fn an_external_credential_rotation_survives_stale_clear_or_replacement() -> Result<()> {
    let f = Fixture::new()?;
    f.save(&json!({"voice":{"tts_provider":"openai"}}))?;
    let service = f.available()?;
    let mut data = f.read()?;
    data["cloud"]["keys"]["service-tts-openai"] = f.seal(OTHER)?.into();
    f.save(&data)?;
    assert!(service
        .runtime
        .set_credential("tts", "openai", Some(SECRET))
        .is_err());
    assert_eq!(f.read()?, data);
    service.shutdown().await?;
    let service = f.available()?;
    data["cloud"]["keys"]["service-tts-openai"] = f.seal(SECRET)?.into();
    f.save(&data)?;
    assert!(service
        .runtime
        .set_credential("tts", "openai", None)
        .is_err());
    check(
        &service,
        "tts",
        "openai",
        "https://api.openai.com/v1/audio/speech",
        "authorization",
        None,
    )?;
    assert_eq!(f.read()?, data);
    service.shutdown().await
}

#[tokio::test]
async fn missing_and_stale_settings_fail_closed_without_losing_other_writers() -> Result<()> {
    let f = Fixture::new()?;
    let s = f.available()?;
    assert!(s.runtime.set_config("speed", &json!(3.)).is_err());
    assert!(!f.file.exists());
    s.shutdown().await?;
    fs::write(&f.file, "{error")?;
    let s = f.available()?;
    assert!(s.runtime.set_config("speed", &json!(3.)).is_err());
    assert_eq!(fs::read_to_string(&f.file)?, "{error");
    s.shutdown().await?;
    let mut document = json!({"voice":{"speed":1.5},"others":{"marker":42}});
    f.save(&document)?;
    let s = f.available()?;
    document["others"]["marker"] = 123.into();
    f.save(&document)?;
    s.runtime.set_config("speed", &json!(3.))?;
    assert_eq!(f.read()?["others"]["marker"], 123);
    document["voice"]["speed"] = 0.75.into();
    f.save(&document)?;
    assert!(s.runtime.set_config("speed", &json!(2.)).is_err());
    assert!(s
        .runtime
        .set_credential("tts", "openai", Some(SECRET))
        .is_err());
    assert_eq!(f.read()?, document);
    assert_eq!(s.state().await?["tts"]["speed"], 3.);
    s.shutdown().await
}

#[test]
fn credentials_cannot_target_unsafe_or_ambiguous_base_urls() {
    for value in [
        "http://example.invalid",
        "https://user:private@example.invalid",
        "https://example.invalid/?query=true",
        "https://example.invalid/a%2fb",
        "https://example.invalid/a/../b",
        "https://example.invalid/path#fragment",
    ] {
        assert!(bound_url(value).is_err());
    }
    for value in [
        "https://example.invalid/v1",
        "http://127.0.0.1:8000/v1",
        "http://[::1]:8000",
    ] {
        assert!(bound_url(value).is_ok());
    }
}

#[tokio::test]
async fn shared_speech_respects_model_account_policy_without_sending_a_request() -> Result<()> {
    let f = Fixture::new()?;
    let base = "https://api.x.ai/v1";
    let mut settings = json!({
        "voice":{"tts_provider":"xai","stt_provider":"xai"},
        "cloud":{"keys":{"xai":f.seal(OTHER)?},"provider_options":{"xai":{"base_url":base}},
            "oauth":{"xai":{"account":"synthetic"}}}
    });
    f.save(&settings)?;
    let speech = f.available()?;
    for (policy, enabled, expected) in [
        ("subscription_only", true, false),
        ("subscription_first", true, false),
        ("try_both", true, false),
        ("unrecognized", true, false),
        ("api_key_only", false, false),
        ("api_key_only", true, true),
    ] {
        settings["cloud"]["xai_credential_policy"] = policy.into();
        settings["cloud"]["provider_options"]["xai"]["enabled"] = enabled.into();
        f.save(&settings)?;
        speech.refresh_credentials()?;
        let state = speech.state().await?;
        for capability in ["tts", "stt"] {
            let row = state[capability]["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == "xai")
                .unwrap();
            assert_eq!(row["configured"], expected);
            assert_eq!(row["available"], expected);
            check(
                &speech,
                capability,
                "xai",
                &format!("{base}/{capability}"),
                "authorization",
                expected.then_some("Bearer shared-synthetic-only"),
            )?;
        }
    }
    settings["cloud"]["oauth"] = json!({});
    settings["cloud"]["xai_credential_policy"] =
        variant1_host::credentials::subscription::XAI_PER_CHAT.into();
    f.save(&settings)?;
    speech.refresh_credentials()?;
    for capability in ["tts", "stt"] {
        check(
            &speech,
            capability,
            "xai",
            &format!("{base}/{capability}"),
            "authorization",
            None,
        )?;
    }
    settings["cloud"]["xai_credential_policy"] = "subscription_only".into();
    f.save(&settings)?;
    check(
        &speech,
        "tts",
        "xai",
        &format!("{base}/tts"),
        "authorization",
        None,
    )?;
    speech.refresh_credentials()?;
    speech.runtime.set_credential("tts", "xai", Some(SECRET))?;
    check(
        &speech,
        "tts",
        "xai",
        &format!("{base}/tts"),
        "authorization",
        Some("Bearer speech-synthetic-only"),
    )?;
    check(
        &speech,
        "stt",
        "xai",
        &format!("{base}/stt"),
        "authorization",
        None,
    )?;
    speech.shutdown().await
}

#[tokio::test]
async fn disabled_and_oauth_model_keys_stay_out_of_speech() -> Result<()> {
    let fixture = Fixture::new()?;
    for cloud in [
        json!({"oauth":{"openai":{"account":"synthetic"}}}),
        json!({"provider_options":{"openai":{"enabled":false}}}),
        json!({"provider_options":{"openai":{"enabled":"false"}}}),
        json!({"provider_options":{"openai":{"synthetic_auth":true}}}),
    ] {
        let mut settings = json!({"voice":{"tts_provider":"openai","tts":{"openai":{"base_url":BASE}}},"cloud":cloud});
        settings["cloud"]["keys"]["openai"] = fixture.seal(OTHER)?.into();
        settings["cloud"]["provider_options"]["openai"]["base_url"] = BASE.into();
        fixture.save(&settings)?;
        let speech = fixture.available()?;
        check(
            &speech,
            "tts",
            "openai",
            &format!("{BASE}/audio/speech"),
            "authorization",
            None,
        )?;
        speech.shutdown().await?;
    }
    Ok(())
}
