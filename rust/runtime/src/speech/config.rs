use super::{catalog::definitions, field, Speech, SpeechTarget};
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use variant1_kernel_supervisor::bridge::canonicalize;

pub(super) fn provider(config: &Value, capability: &str) -> String {
    let (name, default) = if capability == "tts" {
        ("tts_provider", "kokoro")
    } else {
        ("stt_provider", "local")
    };
    match field(config, name) {
        "" => default.into(),
        other => other.to_ascii_lowercase(),
    }
}

pub(super) fn definition(capability: &str, provider: &str) -> Option<&'static Value> {
    definitions()
        .get(capability)?
        .as_array()?
        .iter()
        .find(|row| row["id"] == provider)
}

pub(super) fn options<'a>(cfg: &'a Value, capability: &str, id: &str) -> &'a Value {
    &cfg[capability][id]
}

pub(super) fn voice(cfg: &Value, id: &str) -> String {
    let fields = options(cfg, "tts", id);
    ["voice", "voice_id"]
        .into_iter()
        .map(|key| field(fields, key))
        .find(|v| !v.is_empty())
        .or_else(|| definition("tts", id).map(|d| field(d, "default_voice")))
        .unwrap_or("eve")
        .into()
}

pub(super) fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

pub(super) fn speed(cfg: &Value) -> f64 {
    number(&cfg["speed"]).unwrap_or(1.0).clamp(0.25, 4.0)
}

pub(super) fn config_key(cfg: &Value) -> String {
    let id = provider(cfg, "tts");
    let mut value = json!({"provider":id,"options":options(cfg,"tts",&id).as_object().cloned().unwrap_or_default()});
    let _ = canonicalize(&mut value);
    let mut escaped = String::new();
    for ch in value.to_string().chars() {
        if (' '..='~').contains(&ch) {
            escaped.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                let _ = write!(escaped, "\\u{unit:04x}");
            }
        }
    }
    format!("{:x}", Sha256::digest(escaped.as_bytes()))
}

fn scrub(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|name, _| {
                let key = name.to_ascii_lowercase().replace('-', "_");
                ![
                    "api_key",
                    "apikey",
                    "token",
                    "secret",
                    "password",
                    "authorization",
                    "credential",
                    "access_key",
                    "private_key",
                ]
                .iter()
                .any(|k| key.contains(k))
                    && key != "key"
            });
            map.values_mut().for_each(scrub);
        }
        Value::Array(items) => items.iter_mut().for_each(scrub),
        _ => {}
    }
}

pub(super) fn normalize(mut cfg: Value) -> Value {
    if !cfg.is_object() {
        cfg = json!({});
    }
    scrub(&mut cfg);
    for capability in ["tts", "stt"] {
        cfg[format!("{capability}_provider")] = provider(&cfg, capability).into();
        if !cfg[capability].is_object() {
            cfg[capability] = json!({});
        }
    }
    cfg["speed"] = speed(&cfg).into();
    cfg["auto_tts"] = cfg["auto_tts"].as_bool().unwrap_or(false).into();
    cfg
}

pub(super) fn validate_base(value: &str, provider: &str) -> Result<()> {
    let usable = reqwest::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !value.contains('\\')
            && !value.chars().any(|c| c.is_control() || c.is_whitespace())
    });
    if !usable && provider == "kokoro" {
        bail!("Kokoro needs an HTTP(S) API base URL, for example http://127.0.0.1:8880/v1.");
    }
    ensure!(usable, "Invalid speech provider API base URL.");
    Ok(())
}

fn update(cfg: &mut Value, key: &str, value: &Value) -> Result<bool> {
    match key {
        "tts_enabled" | "auto_tts" => cfg["auto_tts"] = value.as_bool().unwrap_or(false).into(),
        "speed" => {
            let Some(n) = number(value) else {
                return Ok(false);
            };
            cfg["speed"] = n.clamp(0.25, 4.0).into()
        }
        "tts_provider" | "stt_provider" => {
            let id = value
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if id.is_empty() {
                return Ok(false);
            }
            cfg[key] = id.into();
        }
        "voice" => {
            let id = provider(cfg, "tts");
            let mut fields = options(cfg, "tts", &id)
                .as_object()
                .cloned()
                .unwrap_or_default();
            fields.remove("voice_id");
            let name = value.as_str().unwrap_or_default().trim();
            if name.is_empty() {
                fields.remove("voice");
            } else {
                fields.insert("voice".into(), name.into());
            }
            cfg["tts"][id] = fields.into();
        }
        "tts_options" | "stt_options" => {
            let capability = &key[..3];
            let Some(fields) = value["fields"].as_object() else {
                return Ok(false);
            };
            let id = match field(value, "provider") {
                "" => provider(cfg, capability),
                other => other.to_ascii_lowercase(),
            };
            let mut options = options(cfg, capability, &id)
                .as_object()
                .cloned()
                .unwrap_or_default();
            if capability == "tts" && fields.contains_key("voice") {
                options.remove("voice_id");
            }
            options.extend(fields.clone());
            if let Some(url) = fields.get("base_url") {
                let base = url.as_str().unwrap_or("").trim().trim_end_matches('/');
                if !base.is_empty() {
                    validate_base(base, &id)?;
                }
                options.insert("base_url".into(), base.into());
            }
            let mut safe = Value::Object(options);
            scrub(&mut safe);
            cfg[capability][id] = safe;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

impl Speech {
    pub fn config(&self) -> Value {
        self.shared
            .config
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    pub fn set_config(&self, key: &str, value: &Value) -> Result<()> {
        self.set_config_with(key, value, |_, next| {
            self.host
                .save(next)
                .map_err(|_| anyhow!("Speech settings could not be saved."))
        })
        .map(|_| ())
    }

    pub fn selected_voice(&self, id: &str) -> String {
        voice(&self.config(), id)
    }

    pub fn inspect_config<T>(&self, read: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        let _guard = self
            .shared
            .writer
            .lock()
            .map_err(|_| anyhow!("Speech settings unavailable."))?;
        read(&self.config())
    }

    pub fn set_config_with(
        &self,
        key: &str,
        value: &Value,
        save: impl FnOnce(&Value, &Value) -> Result<()>,
    ) -> Result<bool> {
        let _guard = self
            .shared
            .writer
            .lock()
            .map_err(|_| anyhow!("Speech settings unavailable."))?;
        let current = self.config();
        let mut next = current.clone();
        if !update(&mut next, key, value)? {
            return Ok(false);
        }
        save(&current, &next)?;
        *self
            .shared
            .config
            .write()
            .unwrap_or_else(|err| err.into_inner()) = next;
        Ok(true)
    }

    pub fn set_credential(
        &self,
        capability: &str,
        provider: &str,
        key: Option<&str>,
    ) -> Result<()> {
        let _guard = self
            .shared
            .writer
            .lock()
            .map_err(|_| anyhow!("Speech settings unavailable."))?;
        let id = provider.trim().to_ascii_lowercase();
        let cap = capability.trim().to_ascii_lowercase();
        let target = SpeechTarget::new(&cap, &id, &self.config())?;
        self.host
            .credential(&target, key.map(str::trim))
            .map_err(|_| anyhow!("Speech credential could not be saved."))
    }
}
