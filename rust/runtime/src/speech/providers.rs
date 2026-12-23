use super::{
    catalog::definitions,
    config::{options, provider, speed, validate_base, voice},
    definition, fallback, field,
    http::{json_payload, minimax_body, wav},
    Audio, Speech, SpeechTarget, JSON_LIMIT, TEXT_LIMIT,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::path::Path;

fn names(items: impl Iterator<Item = String>) -> Vec<Value> {
    items
        .map(|id| json!({"id":id,"name":id,"language":""}))
        .collect()
}

fn strings(values: &Value) -> impl Iterator<Item = String> + '_ {
    values
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_owned))
}

pub struct SpokenReply(String);

impl From<&str> for SpokenReply {
    fn from(text: &str) -> Self {
        Self(spoken_lead(text))
    }
}

fn spoken_lead(reply: &str) -> String {
    let reply = reply.trim();
    let Some((cut, _)) = reply.char_indices().nth(600) else {
        return reply.to_owned();
    };
    let head = &reply[..cut];
    for separator in ["\n\n", ". ", "! ", "? "] {
        if let Some(index) = head
            .rfind(separator)
            .filter(|i| head[..*i].chars().count() > 120)
        {
            return head[..index + usize::from(separator != "\n\n")]
                .trim()
                .to_owned();
        }
    }
    format!(
        "{}…",
        head.rsplit_once(' ').map_or(head, |(prev, _)| prev).trim()
    )
}

fn decode(text: &str) -> Result<Vec<u8>> {
    ensure!(!text.is_empty(), "Speech provider returned empty audio.");
    STANDARD
        .decode(text)
        .map_err(|_| anyhow!("Invalid encoded audio."))
}

fn extract_audio(provider: &str, data: Vec<u8>) -> Result<Vec<u8>> {
    match provider {
        "kokoro" => {
            ensure!(data.starts_with(b"RIFF") && data.get(8..12)==Some(b"WAVE"),
                "Kokoro server returned non-WAV audio. Configure an OpenAI-compatible speech endpoint with WAV support.");
            Ok(data)
        }
        "mistral" => {
            let payload = json_payload(&data)?;
            decode(fallback(
                field(&payload, "audio_data"),
                field(&payload, "audio"),
            ))
        }
        "gemini" => {
            let payload = json_payload(&data)?;
            let encoded = payload["candidates"][0]["content"]["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|part| {
                    part["inlineData"]["data"]
                        .as_str()
                        .or_else(|| part["inline_data"]["data"].as_str())
                })
                .context("Gemini returned no audio data")?;
            wav(&decode(encoded)?, 24000)
        }
        "minimax" => {
            let payload = json_payload(&data)?;
            let status = &payload["base_resp"]["status_code"];
            ensure!(
                status.is_null() || status == 0 || status == "0",
                "MiniMax speech synthesis failed."
            );
            let raw = field(&payload["data"], "audio");
            ensure!(
                !raw.is_empty()
                    && raw.len().is_multiple_of(2)
                    && raw.bytes().all(|c| c.is_ascii_hexdigit()),
                "Invalid MiniMax audio."
            );
            (0..raw.len())
                .step_by(2)
                .map(|i| Ok(u8::from_str_radix(&raw[i..i + 2], 16)?))
                .collect()
        }
        _ => Ok(data),
    }
}

impl Speech {
    pub async fn list_voices(&self) -> Result<Vec<Value>> {
        self.voices(&self.config()).await
    }

    pub(super) async fn voices(&self, cfg: &Value) -> Result<Vec<Value>> {
        self.running()?;
        let id = provider(cfg, "tts");
        let fields = options(cfg, "tts", &id);
        if id == "kokoro" {
            let base = field(fields, "base_url").trim_end_matches('/');
            if !base.is_empty() {
                validate_base(base, &id)?;
                let request = self.shared.client.get(format!("{base}/audio/voices"));
                let result = self.send(request, None, JSON_LIMIT, 30).await
                    .and_then(|bytes| json_payload(&bytes))
                    .map_err(|_| anyhow!(
                        "Could not load voices from the configured Kokoro server. Check that it is running and its API base URL is correct."
                    ))?;
                return Ok(names(strings(&result["voices"])));
            }
            let (model, voices) = self.shared.assets.kokoro();
            if let Some(engine) = self
                .engines
                .as_ref()
                .filter(|_| model.is_file() && voices.is_file())
            {
                engine.ready().await;
                if !engine.has("kokoro") {
                    return Ok(vec![]);
                }
                let bytes = engine
                    .request(
                        json!({"provider":"kokoro","list":true,"model":model,"voices":voices,
                    "text":"","voice":"","speed":1.0}),
                    )
                    .await?;
                return Ok(names(strings(&json_payload(&bytes)?)));
            }
            return Ok(vec![]);
        }
        if matches!(id.as_str(), "xai" | "elevenlabs") {
            let target = SpeechTarget::new("tts", &id, cfg)?;
            let (path, timeout) = if id == "xai" {
                ("tts/voices", 20)
            } else {
                ("v2/voices", 30)
            };
            let request = self
                .shared
                .client
                .get(format!("{}/{path}", target.requested_base));
            let response = json_payload(
                &self
                    .send(request, Some(&target), JSON_LIMIT, timeout)
                    .await?,
            )?;
            let items = response["voices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    let name = fallback(field(row, "voice_id"), field(row, "id"));
                    if name.is_empty() {
                        return None;
                    }
                    let language = if id == "xai" {
                        fallback(field(row, "language"), "multilingual")
                    } else {
                        ""
                    };
                    Some(json!({
                        "id": name,
                        "name": fallback(field(row, "name"), name),
                        "language": language
                    }))
                });
            return Ok(items.collect());
        }
        let mut values = names(strings(&definitions()["voices"][&id]));
        if values.is_empty() {
            if let Some(row) = definition("tts", &id) {
                values = names(std::iter::once(field(row, "default_voice").into()));
            }
        }
        Ok(values)
    }

    pub async fn speak(
        &self,
        chat: &str,
        reply: &str,
        current: impl Fn() -> bool,
    ) -> Result<Option<Value>> {
        self.speak_if(chat, reply.into(), current, std::future::ready(true))
            .await
    }

    pub async fn speak_if(
        &self,
        chat: &str,
        reply: SpokenReply,
        current: impl Fn() -> bool,
        authorized: impl std::future::Future<Output = bool>,
    ) -> Result<Option<Value>> {
        if reply.0.is_empty() || reply.0 == "…" || !current() {
            return Ok(None);
        }
        let cfg = self.config();
        if cfg["auto_tts"] != true {
            return Ok(None);
        }
        let id = provider(&cfg, "tts");
        if let Some(engine) = &self.engines {
            if matches!(id.as_str(), "edge" | "piper" | "neutts" | "kittentts")
                || (id == "kokoro" && field(options(&cfg, "tts", &id), "base_url").is_empty())
            {
                engine.ready().await;
            }
        }
        let (model, voices) = self.shared.assets.kokoro();
        let local = self.has_module("kokoro") && model.is_file() && voices.is_file();
        if !self
            .rows(&cfg, "tts", local)
            .iter()
            .any(|r| r["id"] == id && r["available"] == true)
            || !authorized.await
            || !current()
        {
            return Ok(None);
        }
        let audio = self.synthesize_snapshot(&cfg, &reply.0, None, "").await?;
        if !current() {
            return Ok(None);
        }
        Ok(Some(
            json!({"type":"speak","session_id":chat,"mime_type":audio.mime_type,"audio":STANDARD.encode(audio.data)}),
        ))
    }

    pub async fn synthesize(&self, text: &str, speed: Option<f64>, voice: &str) -> Result<Audio> {
        self.synthesize_snapshot(&self.config(), text, speed, voice)
            .await
    }

    pub(super) async fn synthesize_snapshot(
        &self,
        cfg: &Value,
        text: &str,
        rate: Option<f64>,
        requested: &str,
    ) -> Result<Audio> {
        self.running()?;
        ensure!(!text.trim().is_empty(), "no text to speak");
        ensure!(text.len() <= TEXT_LIMIT, "Speech text exceeded limit.");
        let id = provider(cfg, "tts");
        let definition = definition("tts", &id).context("Unknown TTS provider.")?;
        let fields = options(cfg, "tts", &id);
        let default = voice(cfg, &id);
        let voice = fallback(requested.trim(), &default);
        let model = fallback(field(fields, "model"), field(definition, "default_model"));
        let speed = rate
            .filter(|n| n.is_finite())
            .unwrap_or_else(|| speed(cfg))
            .clamp(0.25, 4.0);
        let endpoint = field(fields, "base_url").trim_end_matches('/');
        if matches!(id.as_str(), "edge" | "piper" | "neutts" | "kittentts")
            || id == "kokoro" && endpoint.is_empty()
        {
            let mut job =
                json!({"provider":id,"text":text,"voice":voice,"speed":speed,"model":model});
            match id.as_str() {
                "kokoro" => {
                    let (model, voices) = self.shared.assets.kokoro();
                    ensure!(self.engines.is_some()&&model.is_file()&&voices.is_file(),
                        "Kokoro is separately installed. Start a compatible speech server and set its API base URL in Settings > Voice > Kokoro.");
                    job["model"] = json!(model);
                    job["voices"] = json!(voices);
                    job["speed"] = speed.clamp(0.7, 1.4).into();
                    job["list"] = false.into();
                }
                "piper" => {
                    let path = fallback(field(fields, "model_path"), model);
                    ensure!(
                        Path::new(path).is_file(),
                        "Piper needs a user-supplied model_path"
                    );
                    job["model"] = path.into();
                }
                "neutts" => {
                    for name in ["ref_audio", "ref_text"] {
                        let path = field(fields, name);
                        ensure!(
                            Path::new(path).is_file(),
                            "NeuTTS needs ref_audio and ref_text files"
                        );
                        job[name] = path.into();
                    }
                    job["device"] = fallback(field(fields, "device"), "cpu").into();
                }
                "kittentts" => job["clean"] = fields["clean_text"].as_bool().unwrap_or(true).into(),
                _ => {}
            }
            let engine = self
                .engines
                .as_ref()
                .context("Optional speech engine is not installed.")?;
            return engine.synthesize(job).await;
        }
        let target = if id == "kokoro" {
            validate_base(endpoint, &id)?;
            None
        } else {
            Some(SpeechTarget::new("tts", &id, cfg)?)
        };
        let base = target
            .as_ref()
            .map_or(endpoint, |t| t.requested_base.as_str());
        let (url, payload) = match id.as_str() {
            "kokoro" | "openai" | "deepinfra" => (
                format!("{base}/audio/speech"),
                json!({"model":model,"voice":voice,"input":text,"response_format":"wav","speed":speed}),
            ),
            "xai" => {
                let speed = speed.clamp(0.7, 1.5);
                let mut payload = json!({"text":text.trim().chars().take(15000).collect::<String>(),
                    "voice_id":voice,"language":fallback(field(fields,"language"),"en"),
                    "output_format":{"codec":"wav","sample_rate":24000}});
                if speed != 1.0 {
                    payload["speed"] = speed.into();
                }
                (format!("{base}/tts"), payload)
            }
            "elevenlabs" => {
                ensure!(
                    !voice.contains(['/', '\\', '?', '#']) && !matches!(voice, "." | ".."),
                    "Invalid ElevenLabs voice."
                );
                (
                    format!("{base}/v1/text-to-speech/{voice}"),
                    json!({"text":text,"model_id":model}),
                )
            }
            "minimax" => {
                let mut url = reqwest::Url::parse(base)?;
                let group = field(fields, "group_id");
                if !group.is_empty() {
                    url.query_pairs_mut().append_pair("GroupId", group);
                }
                (url.into(), minimax_body(fields, model, text, voice, speed))
            }
            "mistral" => (
                format!("{base}/audio/speech"),
                json!({"model":model,"input":text,"voice_id":voice,"response_format":"wav"}),
            ),
            "gemini" => {
                ensure!(
                    !model.contains(['/', '\\', '?', '#']),
                    "Invalid Gemini speech model."
                );
                (
                    format!("{base}/models/{model}:generateContent"),
                    json!({
                    "contents":[{"parts":[{"text":text}]}],
                    "generationConfig":{"responseModalities":["AUDIO"],"speechConfig":{
                        "voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice}}}}}),
                )
            }
            _ => bail!("Unknown TTS provider."),
        };
        let response = self.post_json(&url, &payload, target.as_ref()).await?;
        Ok(Audio {
            data: extract_audio(&id, response)?,
            mime_type: field(definition, "mime_type"),
        })
    }
}
