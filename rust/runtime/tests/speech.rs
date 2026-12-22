use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
    time::timeout,
};
use variant1_runtime::speech::{Speech, SpeechHost, SpeechTarget};

const WAV:&[u8]=b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\0\0";
const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Host {
    fail: AtomicBool,
    settings: Mutex<Vec<Value>>,
    credentials: Mutex<Vec<(String, String, bool)>>,
    endpoint: Mutex<String>,
}

impl SpeechHost for Host {
    fn save(&self, cfg: &Value) -> Result<()> {
        ensure!(
            !self.fail.load(Ordering::Relaxed),
            "synthetic-private-error"
        );
        self.settings.lock().unwrap().push(cfg.clone());
        Ok(())
    }

    fn credential(&self, target: &SpeechTarget, key: Option<&str>) -> Result<()> {
        ensure!(
            !self.fail.load(Ordering::Relaxed),
            "synthetic-private-error"
        );
        self.credentials.lock().unwrap().push((
            target.capability.into(),
            target.provider.into(),
            key.is_some(),
        ));
        Ok(())
    }

    fn configured(&self, target: &SpeechTarget) -> bool {
        target.requested_base == target.trusted_base && !self.endpoint.lock().unwrap().is_empty()
    }

    fn authorize(&self, target: &SpeechTarget, request: &mut reqwest::Request) -> Result<()> {
        ensure!(self.configured(target), "denied synthetic-private-error");
        let original = request.url().to_string();
        ensure!(
            original.starts_with(target.trusted_base),
            "unexpected destination"
        );
        let address = self.endpoint.lock().unwrap().clone();
        let path = &original[request.url().origin().ascii_serialization().len()..];
        *request.url_mut() = reqwest::Url::parse(&format!("{address}{path}"))?;
        ensure!(
            request.url().host_str() == Some("127.0.0.1"),
            "fixture must stay local"
        );
        target.apply(request, "synthetic-token")?;
        assert!(request.headers().values().any(|h| h.is_sensitive()));
        Ok(())
    }
}

fn service(root: &Path, cfg: Value, host: &Arc<Host>) -> Result<Speech> {
    Ok(Speech::new(root, root, cfg, Value::Null)?.with_host(host.clone()))
}

struct Endpoint {
    base: String,
    incoming: oneshot::Receiver<Vec<u8>>,
    release: Option<oneshot::Sender<()>>,
}

impl Endpoint {
    async fn open(status: u16, body: &[u8], hold: bool) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let body = body.to_owned();
        let (tx, incoming) = oneshot::channel();
        let (release, ready) = oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut buf = vec![];
            let mut block = [0u8; 4096];
            loop {
                let n = stream.read(&mut block).await?;
                ensure!(n > 0 && buf.len() < 1 << 20, "invalid HTTP fixture");
                buf.extend_from_slice(&block[..n]);
                if let Some(n) = buf.windows(4).position(|p| p == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                    let size = headers
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .map(str::parse::<usize>)
                        .transpose()?
                        .unwrap_or(0);
                    if buf.len() >= n + 4 + size {
                        break;
                    }
                }
            }
            let _ = tx.send(buf);
            if hold {
                let _ = ready.await;
            }
            let response = format!(
                "HTTP/1.1 {status} fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await?;
            stream.write_all(&body).await?;
            Ok::<_, anyhow::Error>(())
        });
        Ok(Self {
            base,
            incoming,
            release: Some(release),
        })
    }

    async fn cloud(host: &Host, body: &[u8]) -> Result<Self> {
        let endpoint = Self::open(200, body, false).await?;
        *host.endpoint.lock().unwrap() = endpoint.base.clone();
        Ok(endpoint)
    }

    async fn request(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&timeout(WAIT, &mut self.incoming).await??).into_owned())
    }

    fn release(&mut self) {
        let _ = self.release.take().unwrap().send(());
    }
}

async fn event(rx: &mut mpsc::Receiver<Value>) -> Result<Value> {
    timeout(WAIT, rx.recv())
        .await?
        .ok_or_else(|| anyhow!("closed event queue"))
}

fn body(request: &str) -> Result<Value> {
    Ok(serde_json::from_str(
        request.split_once("\r\n\r\n").unwrap().1,
    )?)
}

#[test]
fn state_matches_python_defaults_keys_and_optional_routes_without_starting_engines() -> Result<()> {
    let tmp = tempfile::Builder::new().prefix("private-").tempdir()?;
    let host = Arc::new(Host::default());
    let service = service(tmp.path(), json!({}), &host)?;
    let state = service.state();
    assert_eq!(state["stt"]["provider"], "local");
    assert_eq!(state["stt"]["providers"].as_array().unwrap().len(), 7);
    assert_eq!(state["tts"]["providers"].as_array().unwrap().len(), 9);
    assert_eq!(state["tts"]["route"], "local");
    assert_eq!(state["tts"]["voice"], "af_nova");
    assert_eq!(state["tts"]["enabled"], false);
    assert_eq!(
        state["tts"]["config_key"],
        "3bea8c8ad956037e0ad6e2aa23c82faca352d1e3715b31bab6d8dada9244c341"
    );
    assert!(!state["tts"]["available"].as_bool().unwrap());
    assert!(!state["stt"]["available"].as_bool().unwrap());
    assert_eq!(fs::read_dir(tmp.path())?.count(), 0);
    service.set_config("tts_provider", &json!(" OpenAI "))?;
    let mut options = json!({"fields": {"voice": "ना🌎", "odd": 0.00001}});
    service.set_config("tts_options", &options)?;
    let public_state = service.state();
    let public_config = service.config();
    options["fields"]["API_KEY"] = json!("private-key");
    options["fields"]["ToKen"] = json!("private-token");
    options["fields"]["secret"] = json!("private-secret");
    service.set_config("tts_options", &options)?;
    assert_eq!(service.state(), public_state);
    assert_eq!(service.config(), public_config);
    assert_eq!(
        service.state()["tts"]["config_key"],
        "d76b69e7778cf6f2154ef60c723e5560525c55b302a3bac4c92149585ff6fba8"
    );
    service.set_config("voice", &json!(""))?;
    assert_eq!(service.state()["tts"]["voice"], "alloy");
    service.set_config("speed", &json!("9.7"))?;
    assert_eq!(service.state()["tts"]["speed"], 4.0);
    service.set_config("speed", &json!(-1))?;
    assert_eq!(service.state()["tts"]["speed"], 0.25);
    Ok(())
}

#[test]
fn speech_edits_validate_urls_and_commit_only_after_persistence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let service = service(tmp.path(), Value::Null, &host)?;
    for url in [
        "file:///speech",
        "http://user:key@localhost/v1",
        "http://localhost/v1?secret=test",
        "http://localhost/#x",
    ] {
        assert!(service
            .set_config("tts_options", &json!({"fields":{"base_url":url}}))
            .is_err());
    }
    assert!(host.settings.lock().unwrap().is_empty());
    service.set_config(
        "tts_options",
        &json!({"fields":{"base_url":" http://127.0.0.1:8880/v1/ "}}),
    )?;
    assert_eq!(
        service.config()["tts"]["kokoro"]["base_url"],
        "http://127.0.0.1:8880/v1"
    );
    let before = service.config();
    host.fail.store(true, Ordering::Relaxed);
    assert!(service
        .set_config("tts_options", &json!({"fields":{"base_url":" "}}))
        .is_err());
    assert_eq!(before, service.config());
    assert_eq!(*host.settings.lock().unwrap(), vec![before]);
    Ok(())
}

#[test]
fn model_discovery_refreshes_preserves_user_paths_and_requires_complete_pairs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let app = root.join("app");
    let data = root.join("data");
    let binary = root.join("runtimes/cpu/whisper-server");
    let drop = data.join("models/speech/whisper");
    let legacy = app.join("models/base/kokoro");
    let kokoro = data.join("models/speech/kokoro");
    for dir in [&drop, &legacy, &kokoro, binary.parent().unwrap()] {
        fs::create_dir_all(dir)?;
    }
    fs::write(&binary, b"fixture")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    for name in ["whisper.dll", "ggml.dll", "ggml-base.dll", "ggml-cpu.dll"] {
        fs::write(binary.parent().unwrap().join(name), b"fixture")?;
    }
    let speech = Speech::new(
        &app,
        &data,
        json!({}),
        json!({"binary":"../runtimes/cpu/whisper-server","model":"missing.bin"}),
    )?;
    assert_eq!(speech.state()["stt"]["available"], false);
    fs::write(drop.join("z.bin"), b"test")?;
    fs::write(drop.join("a.bin"), b"test")?;
    fs::write(drop.join("0.bin.part"), b"test")?;
    fs::write(kokoro.join("kokoro-v1.0.onnx"), b"test")?;
    fs::write(legacy.join("kokoro-v1.0.onnx"), b"test")?;
    fs::write(legacy.join("voices-v1.0.bin"), b"test")?;
    let state = speech.state();
    assert_eq!(state["stt"]["available"], true);
    assert_eq!(
        state["stt"]["model_path"],
        json!(drop.join("a.bin").canonicalize()?)
    );
    assert_eq!(state["stt"]["binary_path"], json!(binary.canonicalize()?));
    assert_eq!(
        state["tts"]["voices_path"],
        json!(legacy.join("voices-v1.0.bin").canonicalize()?)
    );
    fs::write(kokoro.join("voices-v1.0.bin"), b"test")?;
    assert_eq!(
        speech.state()["tts"]["voices_path"],
        json!(kokoro.join("voices-v1.0.bin").canonicalize()?)
    );
    assert_eq!(speech.state()["tts"]["local_available"], false);
    Ok(())
}

#[tokio::test]
async fn kokoro_uses_only_selected_endpoint_pins_mime_and_rejects_silent_fallbacks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let service = service(root.path(), json!({"speed":1.2}), &host)?;
    let select = |url: &str| {
        service.set_config(
            "tts_options",
            &json!({"fields":{"base_url":format!("{url}/v1")}}),
        )
    };
    let mut roster =
        Endpoint::open(200, br#"{"voices":["af_nova","bf_emma",null]}"#, false).await?;
    select(&roster.base)?;
    assert_eq!(
        service.list_voices().await?[1],
        json!({"id":"bf_emma","name":"bf_emma","language":""})
    );
    assert!(roster.request().await?.starts_with("GET /v1/audio/voices "));
    let mut endpoint = Endpoint::open(200, WAV, true).await?;
    select(&endpoint.base)?;
    let (tx, mut rx) = mpsc::channel(8);
    let session = service.session(tx);
    session
        .dispatch(
            "a",
            &json!({"type":"tts:preview","request_id":"r","voice":"bf_emma","text":"Hello"}),
        )
        .await?;
    let request = endpoint.request().await?;
    assert!(request.starts_with("POST /v1/audio/speech "));
    assert!(!request.to_lowercase().contains("authorization:"));
    assert_eq!(
        body(&request)?,
        json!({"model":"kokoro","voice":"bf_emma","input":"Hello","response_format":"wav","speed":1.2})
    );
    service.set_config("tts_provider", &json!("edge"))?;
    endpoint.release();
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"tts:preview","request_id":"r","purpose":"preview",
        "session_id":"","audio":STANDARD.encode(WAV),"mime_type":"audio/wav"})
    );
    service.set_config("tts_provider", &json!("kokoro"))?;
    for status in [200, 302, 503] {
        let bad = Endpoint::open(status, b"<html>synthetic-private-error</html>", false).await?;
        select(&bad.base)?;
        let error = service
            .synthesize("hello", None, "")
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains("synthetic-private-error"));
        assert!(error.contains(if status == 200 { "non-WAV" } else { "HTTP" }));
    }
    Ok(())
}

#[tokio::test]
async fn stale_voice_roster_is_discarded_after_a_same_provider_endpoint_change() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let mut old = Endpoint::open(200, br#"{"voices":["obsolete"]}"#, true).await?;
    let new = Endpoint::open(200, br#"{"voices":["current"]}"#, false).await?;
    let speech = service(
        tmp.path(),
        json!({"tts":{"kokoro":{"base_url":old.base}}}),
        &host,
    )?;
    let (tx, mut rx) = mpsc::channel(8);
    let peer = speech.session(tx);
    peer.dispatch("a", &json!({"type":"tts:voices"})).await?;
    old.request().await?;
    speech.set_config("tts_options", &json!({"fields":{"base_url":new.base}}))?;
    old.release();
    assert!(timeout(Duration::from_millis(60), rx.recv()).await.is_err());
    peer.dispatch("a", &json!({"type":"tts:voices"})).await?;
    let reply = event(&mut rx).await?;
    assert_eq!(reply["items"][0]["id"], "current");
    assert_eq!(reply["config_key"], speech.state()["tts"]["config_key"]);
    Ok(())
}

#[tokio::test]
async fn all_http_tts_adapters_encode_expected_payloads_and_decode_audio() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let speech = service(
        tmp.path(),
        json!({"tts":{"minimax":{"group_id":"x y"},"xai":{"language":"auto"}}}),
        &host,
    )?;
    for (id, route) in [
        ("openai", "/v1/audio/speech"),
        ("deepinfra", "/v1/openai/audio/speech"),
        ("minimax", "/v1/t2a_v2?GroupId=x+y"),
        ("xai", "/v1/tts"),
        ("elevenlabs", "/v1/text-to-speech/custom"),
        ("mistral", "/v1/audio/speech"),
        (
            "gemini",
            "/v1beta/models/gemini-3.1-flash-tts-preview:generateContent",
        ),
    ] {
        let response = match id {
            "minimax" => json!({"base_resp":{"status_code":0},"data":{"audio":"010203"}})
                .to_string()
                .into_bytes(),
            "mistral" => json!({"audio_data":STANDARD.encode(WAV)})
                .to_string()
                .into_bytes(),
            "gemini" => {
                json!({"candidates":[{"content":{"parts":[{"inlineData":{"data":"AAA="}}]}}]})
                    .to_string()
                    .into_bytes()
            }
            "elevenlabs" => vec![1, 2, 3],
            _ => WAV.to_vec(),
        };
        let mut endpoint = Endpoint::cloud(&host, &response).await?;
        speech.set_config("tts_provider", &json!(id))?;
        let result = speech.synthesize("hello", Some(2.5), "custom").await?;
        if matches!(id, "elevenlabs" | "minimax") {
            assert_eq!(result.mime_type, "audio/mpeg");
            assert_eq!(result.data, vec![1, 2, 3])
        } else {
            assert_eq!(result.mime_type, "audio/wav");
            assert_eq!(result.data, WAV);
        }
        let req = endpoint.request().await?;
        assert!(req.starts_with(&format!("POST {route} ")));
        assert!(req.contains(match id {
            "elevenlabs" => "xi-api-key: synthetic-token",
            "gemini" => "x-goog-api-key: synthetic-token",
            _ => "authorization: Bearer synthetic-token",
        }));
        let payload = body(&req)?;
        match id {
            "xai" => assert_eq!(
                payload,
                json!({"text":"hello","voice_id":"custom","language":"auto","speed":1.5,
                "output_format":{"codec":"wav","sample_rate":24000}})
            ),
            "openai" | "deepinfra" => assert_eq!(payload["response_format"], "wav"),
            "minimax" => assert_eq!(payload["voice_setting"]["speed"], 2.5),
            "mistral" => assert_eq!(payload["voice_id"], "custom"),
            "gemini" => assert_eq!(
                payload["generationConfig"]["responseModalities"],
                json!(["AUDIO"])
            ),
            "elevenlabs" => assert_eq!(payload["model_id"], "eleven_multilingual_v2"),
            _ => unreachable!(),
        }
    }
    Ok(())
}

#[tokio::test]
async fn cloud_transcription_uses_correct_multipart_language_order_and_never_starts_whisper(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let speech = service(tmp.path(), json!({"stt":{"xai":{"language":"en"}}}), &host)?;
    for (id, path) in [
        ("xai", "/v1/stt"),
        ("groq", "/openai/v1/audio/transcriptions"),
        ("elevenlabs", "/v1/speech-to-text"),
        ("openai", "/v1/audio/transcriptions"),
        ("deepinfra", "/v1/openai/audio/transcriptions"),
        ("mistral", "/v1/audio/transcriptions"),
    ] {
        speech.set_config("stt_provider", &json!(id))?;
        let mut endpoint = Endpoint::cloud(&host, br#"{"text":" synthetic transcript "}"#).await?;
        let lang = if id == "xai" { None } else { Some("en") };
        assert_eq!(
            speech.transcribe_audio(WAV.to_vec(), lang).await?,
            "synthetic transcript"
        );
        let req = endpoint.request().await?;
        assert!(req.starts_with(&format!("POST {path} ")));
        assert!(req.contains("multipart/form-data"));
        let file = req.find("name=\"file\"; filename=\"audio.wav\"").unwrap();
        assert!(req.find("name=\"language\"\r\n\r\nen").unwrap() < file);
        assert!(req.contains("audio/wav"));
        match id {
            "xai" => assert!(req.find("name=\"format\"\r\n\r\ntrue").unwrap() < file),
            "elevenlabs" => assert!(req.contains("name=\"model_id\"\r\n\r\nscribe_v2")),
            _ => assert!(req.contains("name=\"model\"")),
        }
        assert_eq!(speech.state()["stt"]["local_ready"], false);
    }
    speech.set_config("stt_provider", &json!("xai"))?;
    let mut endpoint = Endpoint::cloud(&host, br#"{"text":"ok"}"#).await?;
    speech.transcribe_audio(WAV.to_vec(), Some("auto")).await?;
    let request = endpoint.request().await?;
    assert!(!request.contains("name=\"format\"") && !request.contains("name=\"language\""));
    Ok(())
}

#[tokio::test]
async fn remote_voice_metadata_and_credentials_respect_target_policy_and_never_echo_keys(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let speech = service(tmp.path(), json!({"tts_provider":"xai"}), &host)?;
    assert!(speech.list_voices().await.is_err());
    for (id, path, language) in [
        ("xai", "/v1/tts/voices", "multilingual"),
        ("elevenlabs", "/v2/voices", ""),
    ] {
        let mut endpoint =
            Endpoint::cloud(&host, br#"{"voices":[{"voice_id":"one","name":"First"}]}"#).await?;
        speech.set_config("tts_provider", &json!(id))?;
        assert_eq!(
            speech.list_voices().await?,
            vec![json!({"id":"one","name":"First","language":language})]
        );
        assert!(endpoint
            .request()
            .await?
            .starts_with(&format!("GET {path} ")));
    }
    speech.set_config("tts_provider", &json!("openai"))?;
    speech.set_config(
        "tts_options",
        &json!({"fields":{"base_url":"http://127.0.0.1:1/unapproved"}}),
    )?;
    assert!(speech.synthesize("hello", None, "").await.is_err());
    let (tx, mut rx) = mpsc::channel(8);
    let session = speech.session(tx);
    for (id, cap, provider, action, success) in [
        ("a", "tts", "openai", "set", true),
        ("b", "tts", "openai", "clear", true),
        ("c", "tts", "kokoro", "set", false),
        ("d", "stt", "local", "clear", false),
        ("e", "stt", "xai", "set", false),
    ] {
        host.fail.store(id == "e", Ordering::Relaxed);
        assert!(
            session
                .dispatch(
                    "a",
                    &json!({"type":format!("speech:credential:{action}"),
            "request_id":id,"capability":cap,"provider":provider,"key":"synthetic-private-value"})
                )
                .await?
        );
        let reply = event(&mut rx).await?;
        assert_eq!(reply["request_id"], id);
        assert!(!reply.to_string().contains("synthetic-private"));
        if success {
            assert_eq!(reply["type"], "speech:accepted");
            let status = event(&mut rx).await?;
            assert_eq!(status["voice"], speech.state());
            assert!(!status.to_string().contains("synthetic-private"));
        } else {
            assert_eq!(reply["type"], "speech:rejected");
        }
    }
    assert_eq!(host.credentials.lock().unwrap().len(), 2);
    Ok(())
}

#[tokio::test]
async fn websocket_interrupt_checks_identity_cancels_before_start_and_remembers_newest_ids(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let speech = service(tmp.path(), json!({"stt_provider":"xai"}), &host)?;
    let (tx, mut rx) = mpsc::channel(8);
    let peer = speech.session(tx);
    assert!(!peer.dispatch("a", &json!({"type":"chat"})).await?);
    let start = json!({"type":"voice:transcribe","session_id":"a","request_id":"r","audio":STANDARD.encode(WAV)});
    peer.dispatch("a", &start).await?;
    assert!(!peer.cancel_transcription("b").await);
    peer.dispatch(
        "a",
        &json!({"type":"voice:transcribe:cancel","request_id":"different","session_id":"a"}),
    )
    .await?;
    assert!(peer.cancel_transcription("a").await);
    assert!(!peer.cancel_transcription("a").await);
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"transcript","request_id":"r","session_id":"a","text":"","cancelled":true})
    );
    peer.dispatch("a", &start).await?;
    assert!(rx.try_recv().is_err());
    for i in 0..40 {
        peer.dispatch(
            "a",
            &json!({"type":"voice:transcribe","request_id":i.to_string(),"session_id":"b"}),
        )
        .await?;
        let rejected = event(&mut rx).await?;
        assert_eq!(
            rejected["error"],
            "chat changed before transcription started"
        );
        assert_eq!(rejected["session_id"], "b");
    }
    for i in 8..40 {
        peer.dispatch(
            "a",
            &json!({"type":"voice:transcribe","request_id":i.to_string(),"session_id":"b"}),
        )
        .await?;
        assert!(rx.try_recv().is_err());
    }
    peer.dispatch(
        "a",
        &json!({"type":"voice:transcribe","request_id":"7","audio":"!"}),
    )
    .await?;
    assert!(event(&mut rx).await?["error"]
        .as_str()
        .unwrap()
        .contains("invalid base64"));
    peer.dispatch(
        "a",
        &json!({"type":"tts:preview","purpose":"chat","session_id":"b"}),
    )
    .await?;
    assert_eq!(
        event(&mut rx).await?["error"],
        "chat changed before speech synthesis started"
    );
    Ok(())
}

#[tokio::test]
async fn replacement_recording_keeps_preview_independent_and_never_delivers_stale_transcripts(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let mut old = Endpoint::open(200, br#"{"text":"obsolete"}"#, true).await?;
    let mut preview = Endpoint::open(200, WAV, true).await?;
    *host.endpoint.lock().unwrap() = old.base.clone();
    let speech = service(
        tmp.path(),
        json!({"stt_provider":"xai","tts":{"kokoro":{"base_url":preview.base}}}),
        &host,
    )?;
    let (tx, mut rx) = mpsc::channel(8);
    let peer = speech.session(tx);
    let record = |request: &str| json!({"type":"voice:transcribe","request_id":request,"audio":STANDARD.encode(WAV)});
    peer.dispatch("chat", &record("old")).await?;
    old.request().await?;
    peer.dispatch(
        "chat",
        &json!({"type":"tts:preview","request_id":"read","purpose":"chat",
        "text":"अ".repeat(12010)}),
    )
    .await?;
    assert_eq!(
        body(&preview.request().await?)?["input"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        12000
    );
    let _next = Endpoint::cloud(&host, br#"{"text":"current"}"#).await?;
    peer.dispatch("chat", &record("new")).await?;
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"transcript","request_id":"old","session_id":"chat","text":"","cancelled":true})
    );
    old.release();
    assert_eq!(event(&mut rx).await?["type"], "engine");
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"transcript","request_id":"new","session_id":"chat","text":"current"})
    );
    peer.dispatch(
        "chat",
        &json!({"type":"tts:preview:cancel","request_id":"wrong"}),
    )
    .await?;
    assert!(!peer.cancel("other").await);
    assert!(peer.cancel("chat").await);
    let terminal = event(&mut rx).await?;
    assert_eq!(terminal["request_id"], "read");
    assert_eq!(terminal["cancelled"], true);
    preview.release();
    assert!(timeout(Duration::from_millis(50), rx.recv()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn closing_socket_and_shutdown_stop_pending_work_without_stale_events() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    for shutdown in [false, true] {
        let mut delayed = Endpoint::open(200, WAV, true).await?;
        let speech = service(
            tmp.path(),
            json!({"tts":{"kokoro":{"base_url":delayed.base}}}),
            &host,
        )?;
        let (tx, mut rx) = mpsc::channel(4);
        let peer = speech.session(tx);
        peer.dispatch("chat", &json!({"type":"tts:preview","request_id":"r"}))
            .await?;
        delayed.request().await?;
        if shutdown {
            speech.shutdown().await?
        } else {
            peer.close()
        }
        delayed.release();
        assert!(timeout(Duration::from_millis(50), rx.recv()).await.is_err());
        assert!(peer
            .dispatch("chat", &json!({"type":"tts:preview"}))
            .await
            .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn automatic_speech_only_emits_the_active_turn_and_trims_at_a_paragraph() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let mut endpoint = Endpoint::open(200, WAV, true).await?;
    let speech = service(
        tmp.path(),
        json!({"tts":{"kokoro":{"base_url":endpoint.base}}}),
        &host,
    )?;
    assert!(speech.speak("chat", "hello", || true).await?.is_none());
    speech.set_config("auto_tts", &json!(true))?;
    assert!(speech.speak("chat", "hello", || false).await?.is_none());
    assert!(speech.speak("chat", "…", || true).await?.is_none());
    assert!(timeout(
        Duration::from_secs(1),
        speech.speak_if("chat", "revoked".into(), || true, async { false })
    )
    .await??
    .is_none());
    let active = Arc::new(AtomicBool::new(true));
    let next = active.clone();
    let worker = speech.clone();
    let text = format!("{}\n\n{}", "abc ".repeat(42), "ठ ".repeat(400));
    let request = tokio::spawn(async move {
        worker
            .speak("chat", &text, || next.load(Ordering::Relaxed))
            .await
    });
    assert_eq!(
        body(&endpoint.request().await?)?["input"],
        "abc ".repeat(42).trim_end()
    );
    active.store(false, Ordering::Relaxed);
    endpoint.release();
    assert!(request.await??.is_none());
    let endpoint = Endpoint::open(200, WAV, false).await?;
    speech.set_config("tts_options", &json!({"fields":{"base_url":endpoint.base}}))?;
    assert_eq!(
        speech.speak("chat", "short", || true).await?,
        Some(json!({"type":"speak",
        "mime_type":"audio/wav","session_id":"chat","audio":STANDARD.encode(WAV)}))
    );
    Ok(())
}

#[tokio::test]
async fn accepted_settings_publish_status_then_voice_refresh_and_persistence_errors_are_correlated(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let speech = service(tmp.path(), Value::Null, &host)?;
    let (tx, mut rx) = mpsc::channel(8);
    let peer = speech.session(tx);
    peer.dispatch(
        "a",
        &json!({"type":"tts:set","request_id":"r","key":"tts_provider","value":"openai"}),
    )
    .await?;
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"speech:accepted","request_id":"r"})
    );
    assert_eq!(event(&mut rx).await?["voice"], speech.state());
    let roster = event(&mut rx).await?;
    assert_eq!(roster["type"], "tts:voices");
    assert_eq!(roster["current"], "alloy");
    assert_eq!(roster["provider"], "openai");
    host.fail.store(true, Ordering::Relaxed);
    peer.dispatch(
        "a",
        &json!({"type":"tts:set","request_id":"bad","key":"voice","value":"echo"}),
    )
    .await?;
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"speech:rejected","request_id":"bad","error":"Speech settings could not be saved."})
    );
    assert_eq!(speech.state()["tts"]["voice"], "alloy");
    Ok(())
}

#[cfg(unix)]
fn script(root: &Path, name: &str, source: &str) -> Result<Option<std::path::PathBuf>> {
    use std::os::unix::fs::PermissionsExt;
    let python = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend/.venv/bin/python");
    if !python.is_file() {
        eprintln!("Skipping speech subprocess fixture without the checkout Python environment");
        return Ok(None);
    }
    let path = root.join(name);
    let python = python.to_str().unwrap().replace('\'', "'\\''");
    fs::write(
        &path,
        format!("#!/bin/sh\nexec '{python}' -I -B \"$0.py\" \"$@\"\n"),
    )?;
    fs::write(path.with_extension("py"), source)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(Some(path))
}

#[cfg(unix)]
async fn wait_until(condition: impl FnMut() -> bool) -> Result<()> {
    wait_for_process(WAIT, condition).await
}

#[cfg(unix)]
async fn wait_for_process(limit: Duration, mut condition: impl FnMut() -> bool) -> Result<()> {
    timeout(limit, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

#[cfg(unix)]
#[path = "speech/discovery.rs"]
mod discovery;

#[cfg(unix)]
const WHISPER: &str = r#"
import argparse, http.server, json, os, pathlib, socketserver, time
p=argparse.ArgumentParser()
p.add_argument("-m")
p.add_argument("--port",type=int)
p.add_argument("--host")
p.add_argument("-t")
args=p.parse_args()
assert args.host=="127.0.0.1" and args.t=="2"
assert pathlib.Path(args.m).read_bytes()==b"fixture"
assert not any(k.upper().startswith("VARIANT1_") for k in os.environ)
with open("launches","a") as f: f.write(str(args.port)+"\n")
if pathlib.Path("fail-before-ready").exists(): raise SystemExit(23)
while not pathlib.Path("start").exists(): time.sleep(0.01)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(404)
        self.end_headers()
    def do_POST(self):
        assert self.path=="/inference"
        retire=pathlib.Path("retire").exists()
        data=self.rfile.read(int(self.headers["Content-Length"]))
        assert b'name="response_format"\r\n\r\njson' in data
        assert b'name="temperature"\r\n\r\n0' in data
        assert b'filename="audio.wav"' in data
        lang=data.split(b'name="language"\r\n\r\n')[1].split(b"\r\n")[0]
        body=json.dumps({"text":lang.decode()}).encode()
        self.send_response(200)
        self.send_header("Content-Length",str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        if retire: self.server.done=True
server=socketserver.TCPServer((args.host,args.port),Handler)
server.done=False
while not server.done: server.handle_request()
"#;

#[cfg(unix)]
async fn whisper(root: &Path) -> Result<Option<Speech>> {
    let Some(binary) = script(root, "whisper-fixture", WHISPER)? else {
        return Ok(None);
    };
    let model = root.join("test.bin");
    fs::write(&model, b"fixture")?;
    let cfg = json!({"binary":binary,"model":model,"port":0,"threads":2,"language":"auto"});
    Ok(Some(Speech::new(
        root,
        root,
        json!({"stt":{"local":{"language":"es"}}}),
        cfg,
    )?))
}

#[cfg(unix)]
#[tokio::test]
async fn whisper_coalesces_startup_survives_cancelled_waiter_and_reaps_before_restart() -> Result<()>
{
    use anyhow::Context;
    const STARTUP: Duration = Duration::from_secs(15);

    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let Some(speech) = whisper(root).await? else {
        return Ok(());
    };
    let launches = root.join("launches");
    let first = speech.clone();
    let waiter = tokio::spawn(async move { first.transcribe_audio(WAV.to_vec(), None).await });
    wait_for_process(STARTUP, || launches.exists())
        .await
        .context("waiting for the first Whisper fixture process")?;
    waiter.abort();
    assert!(waiter.await.is_err());
    let next = speech.clone();
    let simultaneous =
        tokio::spawn(async move { next.transcribe_audio(WAV.to_vec(), Some("en")).await });
    fs::write(root.join("start"), [])?;
    let result = timeout(STARTUP, speech.transcribe_audio(WAV.to_vec(), None))
        .await
        .context("waiting for initial Whisper transcription")??;
    assert_eq!(result, "es");
    assert_eq!(
        timeout(WAIT, simultaneous)
            .await
            .context("waiting for concurrent Whisper transcription")???,
        "en"
    );
    assert_eq!(fs::read_to_string(&launches)?.lines().count(), 1);
    assert_eq!(speech.state()["stt"]["local_ready"], true);
    for generation in 1..=3 {
        fs::write(root.join("retire"), [])?;
        assert_eq!(
            speech
                .transcribe_audio(WAV.to_vec(), Some("detect"))
                .await?,
            "auto"
        );
        wait_until(|| speech.state()["stt"]["local_ready"] == false)
            .await
            .with_context(|| format!("waiting for Whisper generation {generation} to exit"))?;
        fs::remove_file(root.join("retire"))?;
        let (first, second) = timeout(STARTUP, async {
            tokio::try_join!(
                speech.transcribe_audio(WAV.to_vec(), None),
                speech.transcribe_audio(WAV.to_vec(), Some("fr")),
            )
        })
        .await
        .with_context(|| format!("restarting Whisper after generation {generation}"))??;
        assert_eq!((first.as_str(), second.as_str()), ("es", "fr"));
        assert_eq!(
            fs::read_to_string(&launches)?.lines().count(),
            generation + 1
        );
    }
    let ports = fs::read_to_string(&launches)?;
    assert_eq!(ports.lines().count(), 4);
    timeout(WAIT, speech.shutdown())
        .await
        .context("stopping the final Whisper fixture process")??;
    assert_eq!(speech.state()["stt"]["local_ready"], false);
    for port in ports.lines() {
        assert!(tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .is_err());
    }
    assert!(speech.transcribe_audio(WAV.to_vec(), None).await.is_err());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn whisper_exit_before_ready_fails_once_without_sending_audio() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let Some(speech) = whisper(root).await? else {
        return Ok(());
    };
    fs::write(root.join("fail-before-ready"), [])?;
    let error = timeout(WAIT, speech.transcribe_audio(WAV.to_vec(), None))
        .await?
        .unwrap_err();
    assert!(error.to_string().contains("exited (code 23)"), "{error}");
    assert!(!speech.state()["stt"]["local_ready"].as_bool().unwrap());
    assert_eq!(
        fs::read_to_string(root.join("launches"))?.lines().count(),
        1
    );
    timeout(WAIT, speech.shutdown()).await??;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_during_whisper_startup_settles_waiters_without_replacement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let Some(speech) = whisper(tmp.path()).await? else {
        return Ok(());
    };
    let first = speech.clone();
    let waiter = tokio::spawn(async move { first.transcribe_audio(WAV.to_vec(), None).await });
    let launches = tmp.path().join("launches");
    wait_until(|| launches.exists()).await?;
    timeout(WAIT, speech.shutdown()).await??;
    assert!(waiter.await?.is_err());
    assert_eq!(fs::read_to_string(launches)?.lines().count(), 1);
    assert_eq!(speech.state()["stt"]["local_ready"], false);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn isolated_python_adapter_uses_only_installed_engines_and_cancels_queued_work() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let Some(python) = script(
        root,
        "speech-fixture",
        r#"
import os,sys,types,time,pathlib,importlib.util
assert sys.flags.isolated and sys.dont_write_bytecode
assert sys.argv[1:4]==["-I","-B","-c"]
assert os.environ["HF_HUB_OFFLINE"]=="1"
assert not any(k.upper().startswith("VARIANT1_") for k in os.environ)
class Piper:
    @staticmethod
    def load(path):
        assert pathlib.Path(path).read_bytes()==b"model"
        return Piper()
    def synthesize_wav(self,text,stream,syn_config):
        with open("synthesized","a") as f: f.write(text+"\n")
        if text=="slow": time.sleep(20)
        assert syn_config["length_scale"]==0.5
        stream.setnchannels(1)
        stream.setsampwidth(2)
        stream.setframerate(24000)
        stream.writeframes(b"\0\0")
piper=types.ModuleType("piper")
piper.PiperVoice=Piper
piper.SynthesisConfig=dict
sys.modules["piper"]=piper
importlib.util.find_spec=lambda name: object() if name=="piper" else None
if not pathlib.Path("probe").exists():
    pathlib.Path("probe").touch()
    while not pathlib.Path("enable").exists(): time.sleep(0.01)
exec(sys.argv[4])
"#,
    )?
    else {
        return Ok(());
    };
    let model = root.join("piper.onnx");
    fs::write(&model, b"model")?;
    let service = Speech::new(
        root,
        root,
        json!({"tts_provider":"piper","tts":{"piper":{"model_path":model}},"speed":2.0}),
        Value::Null,
    )?
    .with_python(&python)?;
    wait_until(|| root.join("probe").exists()).await?;
    assert_eq!(service.state()["tts"]["available"], false);
    fs::write(root.join("enable"), [])?;
    wait_until(|| service.state()["tts"]["available"] == true).await?;
    let (tx, mut rx) = mpsc::channel(4);
    let session = service.session(tx);
    session
        .dispatch(
            "a",
            &json!({"type":"tts:preview","request_id":"slow","text":"slow"}),
        )
        .await?;
    wait_until(|| root.join("synthesized").exists()).await?;
    let queued = service.clone();
    let pending = tokio::spawn(async move { queued.synthesize("stale", None, "").await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    pending.abort();
    assert!(pending.await.is_err());
    assert!(session.cancel("a").await);
    assert_eq!(event(&mut rx).await?["cancelled"], true);
    let result = timeout(WAIT, service.synthesize("current", None, "")).await??;
    assert_eq!(result.data, WAV);
    assert_eq!(
        fs::read_to_string(root.join("synthesized"))?,
        "slow\ncurrent\n"
    );
    timeout(WAIT, service.shutdown()).await??;
    Ok(())
}

#[tokio::test]
async fn cancellation_after_inference_controls_the_pending_terminal_under_backpressure(
) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(Host::default());
    let _endpoint = Endpoint::cloud(&host, br#"{"text":"obsolete"}"#).await?;
    let speech = service(tmp.path(), json!({"stt_provider":"groq"}), &host)?;
    let (tx, mut rx) = mpsc::channel(1);
    let peer = Arc::new(speech.session(tx));
    peer.dispatch(
        "a",
        &json!({"type":"voice:transcribe","request_id":"delayed","audio":STANDARD.encode(WAV)}),
    )
    .await?;
    timeout(WAIT, async {
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let cancel = peer.clone();
    let cancelled = tokio::spawn(async move { cancel.cancel_transcription("a").await });
    tokio::task::yield_now().await;
    assert_eq!(event(&mut rx).await?["type"], "engine");
    assert!(cancelled.await?);
    assert_eq!(
        event(&mut rx).await?,
        json!({"type":"transcript","request_id":"delayed","session_id":"a","cancelled":true,"text":""})
    );
    assert!(rx.try_recv().is_err());
    Ok(())
}
