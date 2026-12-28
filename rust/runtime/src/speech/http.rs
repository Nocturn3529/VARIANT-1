use super::{
    config::{number, options},
    fallback, field, Speech, SpeechTarget, AUDIO_LIMIT, JSON_LIMIT,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{
    multipart::{Form, Part},
    RequestBuilder,
};
use serde_json::{json, Value};
use std::time::Duration;

pub(super) fn wav(pcm: &[u8], rate: u32) -> Result<Vec<u8>> {
    ensure!(
        !pcm.is_empty()
            && pcm.len().is_multiple_of(2)
            && pcm.len() <= AUDIO_LIMIT
            && (1..=384000).contains(&rate),
        "Invalid speech samples."
    );
    let mut bytes = Vec::with_capacity(44 + pcm.len());
    let len = pcm.len() as u32;
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(len + 36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(2 * rate).to_le_bytes());
    bytes.extend_from_slice(b"\x02\0\x10\0data");
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(pcm);
    Ok(bytes)
}

pub(super) fn json_payload(bytes: &[u8]) -> Result<Value> {
    variant1_kernel_supervisor::bridge::parse_payload(bytes)
        .map_err(|_| anyhow!("Invalid speech provider response."))
}

impl Speech {
    pub(super) async fn send(
        &self,
        request: RequestBuilder,
        target: Option<&SpeechTarget>,
        limit: usize,
        timeout: u64,
    ) -> Result<Vec<u8>> {
        self.running()?;
        let mut request = request
            .timeout(Duration::from_secs(timeout))
            .build()
            .map_err(|_| anyhow!("Invalid speech provider request."))?;
        if let Some(target) = target {
            self.host.authorize(target, &mut request).map_err(|_| {
                if target.provider == "xai" {
                    anyhow!("xAI cloud speech needs an xAI API key or connected subscription.")
                } else {
                    let name = super::definition(target.capability, target.provider)
                        .map(|d| field(d, "name"))
                        .unwrap_or("Speech provider");
                    anyhow!("{name} needs an API key")
                }
            })?;
        }
        let mut stopping = self.shared.stopping.subscribe();
        ensure!(!*stopping.borrow(), "Speech service stopped.");
        let request = async {
            let mut response = self.shared.client.execute(request).await.map_err(|e| {
                if e.is_timeout() {
                    anyhow!("Speech provider request timed out.")
                } else {
                    anyhow!("Speech provider request failed.")
                }
            })?;
            ensure!(
                response.status().is_success(),
                "Speech provider returned HTTP {}",
                response.status().as_u16()
            );
            ensure!(
                response.content_length().is_none_or(|n| n <= limit as u64),
                "Speech response exceeded limit."
            );
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| anyhow!("Speech response interrupted."))?
            {
                ensure!(
                    bytes.len() + chunk.len() <= limit,
                    "Speech response exceeded limit."
                );
                bytes.extend_from_slice(&chunk);
            }
            ensure!(
                !bytes.is_empty(),
                "Speech provider returned an empty response."
            );
            Ok(bytes)
        };
        tokio::select! {
            _ = stopping.changed() => bail!("Speech service stopped."),
            answer = request => answer,
        }
    }

    pub(super) async fn post_json(
        &self,
        url: &str,
        body: &Value,
        target: Option<&SpeechTarget>,
    ) -> Result<Vec<u8>> {
        let request = self
            .shared
            .client
            .post(url)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body)?);
        let request = if target.is_some_and(|t| t.provider == "elevenlabs") {
            request.header("accept", "audio/mpeg")
        } else {
            request
        };
        self.send(
            request,
            target,
            AUDIO_LIMIT,
            if target.is_some_and(|t| t.provider == "xai") {
                60
            } else {
                90
            },
        )
        .await
    }

    pub async fn transcribe_audio(&self, wav: Vec<u8>, language: Option<&str>) -> Result<String> {
        self.transcribe_snapshot(&self.config(), wav, language)
            .await
    }

    pub(super) async fn transcribe_snapshot(
        &self,
        cfg: &Value,
        wav: Vec<u8>,
        language: Option<&str>,
    ) -> Result<String> {
        self.running()?;
        ensure!(!wav.is_empty(), "no audio captured");
        ensure!(wav.len() <= AUDIO_LIMIT, "Recording exceeded limit.");
        let id = super::provider(cfg, "stt");
        let definition = super::definition("stt", &id).context("Unknown STT provider.")?;
        let fields = options(cfg, "stt", &id);
        let language = fallback(
            language.unwrap_or_default().trim(),
            field(fields, "language"),
        );
        let language = match language.to_ascii_lowercase().as_str() {
            "" | "auto" | "none" | "detect" => None,
            _ => Some(language),
        };
        let mut form = Form::new();
        let (url, target, timeout) = if id == "local" {
            let base = self.shared.whisper.ensure(cfg).await?;
            form = form
                .text("response_format", "json")
                .text("temperature", "0")
                .text(
                    "language",
                    language
                        .unwrap_or_else(|| self.shared.whisper.language())
                        .to_owned(),
                );
            (format!("{base}/inference"), None, 60)
        } else {
            let target = SpeechTarget::new("stt", &id, cfg)?;
            let (suffix, timeout) = match id.as_str() {
                "xai" => {
                    if language.is_some() {
                        form = form.text("format", "true");
                    }
                    ("stt", 120)
                }
                _ => {
                    let model =
                        fallback(field(fields, "model"), field(definition, "default_model"));
                    if id == "elevenlabs" {
                        form = form.text("model_id", model.to_owned());
                        ("v1/speech-to-text", 90)
                    } else {
                        form = form.text("model", model.to_owned());
                        ("audio/transcriptions", 90)
                    }
                }
            };
            if let Some(language) = language {
                form = form.text("language", language.to_owned());
            }
            (
                format!("{}/{suffix}", target.requested_base),
                Some(target),
                timeout,
            )
        };
        let form = form.part(
            "file",
            Part::bytes(wav)
                .file_name("audio.wav")
                .mime_str("audio/wav")?,
        );
        let response = self
            .send(
                self.shared.client.post(url).multipart(form),
                target.as_ref(),
                JSON_LIMIT,
                timeout,
            )
            .await?;
        let text = match json_payload(&response) {
            Ok(body) => fallback(field(&body, "text"), field(&body, "transcript")).to_owned(),
            Err(_) if id != "xai" => String::from_utf8(response)?.trim().to_owned(),
            Err(error) => return Err(error),
        };
        ensure!(
            !text.is_empty() || id == "local",
            "{id} transcription returned no text"
        );
        Ok(text)
    }
}

pub(super) fn minimax_body(
    fields: &Value,
    model: &str,
    text: &str,
    voice: &str,
    speed: f64,
) -> Value {
    json!({"model":model,"text":text,"stream":false,
        "voice_setting":{"voice_id":voice,"speed":speed,"vol":number(&fields["volume"]).unwrap_or(1.0),
            "pitch":number(&fields["pitch"]).unwrap_or(0.0) as i64,"emotion":fallback(field(fields,"emotion"),"neutral")},
        "audio_setting":{"sample_rate":32000,"bitrate":128000,"format":"mp3","channel":1}})
}
