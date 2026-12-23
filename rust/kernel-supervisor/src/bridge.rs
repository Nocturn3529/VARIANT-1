use std::io::{self, Read, Write};

use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use serde_json::{json, Number, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const SCHEMA: &str = "variant1.kernel-bridge.v3";
pub const HANDSHAKE: &str = "variant1.kernel-handshake.v3";
pub const DEFAULT_MAX_FRAME_BYTES: usize = 1_048_576;

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("bridge secret, nonce and generation are required")]
    Configuration,
    #[error("bridge frame length outside configured bounds")]
    Length,
    #[error("bridge frame must be a JSON object")]
    Object,
    #[error("invalid bridge number")]
    Number,
    #[error("ambiguous JSON object key in bridge payload")]
    ReservedKey,
    #[error("bridge authentication failed")]
    Authentication,
    #[error("unsupported bridge schema or handshake")]
    Schema,
    #[error("stale bridge generation or nonce")]
    Generation,
    #[error("invalid or mismatched bridge request ID")]
    Request,
    #[error("reading bridge frame: {0}")]
    Io(#[from] std::io::Error),
    #[error("encoding or decoding bridge frame: {0}")]
    Json(#[from] serde_json::Error),
}

type Result<T> = std::result::Result<T, BridgeError>;
pub type ResponseFrames = Box<dyn Iterator<Item = Result<Vec<u8>>> + Send>;

pub fn parse_payload(bytes: &[u8]) -> Result<Value> {
    for object in bytes.split(|&byte| byte == b'{').skip(1) {
        let first = object.trim_ascii_start();
        if first.starts_with(br#""$"#) || first.starts_with(br#""\u0024"#) {
            let mut key = serde_json::Deserializer::from_slice(first).into_iter::<String>();
            if matches!(key.next(), Some(Ok(name)) if name == "$serde_json::private::Number") {
                return Err(BridgeError::ReservedKey);
            }
        }
    }
    Ok(serde_json::from_slice(bytes)?)
}

struct FrameBuffer {
    bytes: Vec<u8>,
    remaining: usize,
}

impl Write for FrameBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(buf);
        self.remaining -= buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Bridge<'a> {
    key: Hmac<Sha256>,
    nonce: &'a str,
    generation: u64,
    limit: usize,
}

impl<'a> Bridge<'a> {
    pub fn new(secret: &[u8], nonce: &'a str, generation: u64, max_bytes: usize) -> Result<Self> {
        if secret.is_empty() || nonce.is_empty() || generation == 0 {
            return Err(BridgeError::Configuration);
        }
        Ok(Self {
            key: Hmac::new_from_slice(secret).map_err(|_| BridgeError::Configuration)?,
            nonce,
            generation,
            limit: max_bytes.clamp(1024, u32::MAX as usize),
        })
    }

    pub fn encode(&self, payload: Value) -> Result<Vec<u8>> {
        self.check_envelope(&payload)?;
        self.check_identity(&payload, None, false)?;
        signed_frame(&self.key, payload, self.limit)
    }

    pub fn response(&self, payload: Value) -> Result<ResponseFrames> {
        self.check_envelope(&payload)?;
        let host_error = payload["ok"] == false
            && payload.get("op").is_none()
            && matches!(
                payload["error"]["code"].as_str(),
                Some("bridge_protocol_error" | "bridge_host_error")
            );
        self.check_identity(&payload, None, host_error)?;
        let identity = json!({
            "schema": SCHEMA, "nonce": self.nonce, "generation": self.generation,
            "request_id": payload["request_id"],
        });
        let raw = signed_frame(&self.key, payload, usize::MAX)?;
        let size = raw.len() - 4;
        let limit = self.limit;
        if size <= limit {
            return Ok(Box::new(std::iter::once(Ok(raw))));
        }

        let mut probe = identity.clone();
        probe["response_part"] = size.into();
        probe["data"] = "".into();
        let overhead = signed_frame(&self.key, probe, limit)?.len() - 4;
        let chunk = 3 * ((limit - overhead) / 4);
        if chunk == 0 {
            return Err(BridgeError::Length);
        }
        let count = size.div_ceil(chunk);
        let mut header = identity.clone();
        header["response_stream"] = json!({
            "bytes": size, "parts": count, "sha256": format!("{:x}", Sha256::digest(&raw[4..])),
        });
        let first = signed_frame(&self.key, header, limit)?;
        let key = self.key.clone();
        let parts = (4..raw.len())
            .step_by(chunk)
            .enumerate()
            .map(move |(index, start)| {
                let mut part = identity.clone();
                part["response_part"] = index.into();
                part["data"] = STANDARD
                    .encode(&raw[start..raw.len().min(start + chunk)])
                    .into();
                signed_frame(&key, part, limit)
            });
        Ok(Box::new(std::iter::once(Ok(first)).chain(parts)))
    }

    pub fn read(&self, input: &mut impl Read, expected_request_id: Option<&str>) -> Result<Value> {
        let mut prefix = [0; 4];
        input.read_exact(&mut prefix)?;
        let size = u32::from_be_bytes(prefix) as usize;
        if size == 0 || size > self.limit {
            return Err(BridgeError::Length);
        }
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes)?;
        self.decode(&bytes, expected_request_id)
    }

    pub fn decode(&self, body: &[u8], expected_request_id: Option<&str>) -> Result<Value> {
        let payload = self.authenticate(body)?;
        self.check_identity(&payload, expected_request_id, false)?;
        Ok(payload)
    }

    pub fn authenticate(&self, body: &[u8]) -> Result<Value> {
        if body.is_empty() || body.len() > self.limit {
            return Err(BridgeError::Length);
        }
        let mut payload = parse_payload(body)?;
        let object = payload.as_object_mut().ok_or(BridgeError::Object)?;
        let mac = object.remove("mac").ok_or(BridgeError::Authentication)?;
        let tag = decode_mac(mac.as_str().ok_or(BridgeError::Authentication)?)?;
        payload_mac(&self.key, &mut payload)?
            .verify_slice(&tag)
            .map_err(|_| BridgeError::Authentication)?;
        self.check_envelope(&payload)?;
        Ok(payload)
    }

    fn check_envelope(&self, payload: &Value) -> Result<()> {
        if !payload.is_object() {
            return Err(BridgeError::Object);
        }
        if payload["schema"] != SCHEMA {
            return Err(BridgeError::Schema);
        }
        if payload["nonce"] != self.nonce {
            return Err(BridgeError::Generation);
        }
        Ok(())
    }

    fn check_identity(
        &self,
        payload: &Value,
        expected_request_id: Option<&str>,
        host_error: bool,
    ) -> Result<()> {
        if payload["op"] == "handshake" && payload["handshake"] != HANDSHAKE {
            return Err(BridgeError::Schema);
        }
        if payload["generation"].as_u64() != Some(self.generation) {
            return Err(BridgeError::Generation);
        }
        let id = payload["request_id"].as_str().ok_or(BridgeError::Request)?;
        if (!host_error && (id.is_empty() || id.chars().count() > 160))
            || expected_request_id.is_some_and(|s| id != s)
        {
            return Err(BridgeError::Request);
        }
        Ok(())
    }
}

fn payload_mac(key: &Hmac<Sha256>, payload: &mut Value) -> Result<Hmac<Sha256>> {
    canonicalize(payload)?;
    let mut mac = key.clone();
    serde_json::to_writer(&mut mac, payload)?;
    Ok(mac)
}

fn signed_frame(key: &Hmac<Sha256>, mut payload: Value, limit: usize) -> Result<Vec<u8>> {
    payload
        .as_object_mut()
        .ok_or(BridgeError::Object)?
        .remove("mac");
    let tag = payload_mac(key, &mut payload)?.finalize().into_bytes();
    payload["mac"] = Value::String(format!("{tag:x}"));
    payload
        .as_object_mut()
        .ok_or(BridgeError::Object)?
        .sort_keys();
    let mut buf = FrameBuffer {
        bytes: vec![0; 4],
        remaining: limit,
    };
    if let Err(e) = serde_json::to_writer(&mut buf, &payload) {
        if e.io_error_kind() == Some(io::ErrorKind::WriteZero) {
            return Err(BridgeError::Length);
        }
        return Err(e.into());
    }
    let size = u32::try_from(buf.bytes.len() - 4).map_err(|_| BridgeError::Length)?;
    buf.bytes[..4].copy_from_slice(&size.to_be_bytes());
    Ok(buf.bytes)
}

fn decode_mac(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(BridgeError::Authentication);
    }
    let mut result = [0; 32];
    for (i, b) in result.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
            .map_err(|_| BridgeError::Authentication)?;
    }
    Ok(result)
}

pub fn canonicalize(value: &mut Value) -> Result<()> {
    match value {
        Value::Object(fields) => {
            fields.sort_keys();
            fields.values_mut().try_for_each(canonicalize)?;
        }
        Value::Array(values) => values.iter_mut().try_for_each(canonicalize)?,
        Value::Number(number) if number.as_str() == "-0" => *number = 0.into(),
        Value::Number(number) if number.as_str().contains(['.', 'E', 'e']) => {
            *number = python_float(number)?;
        }
        _ => {}
    }
    Ok(())
}

fn python_float(number: &Number) -> Result<Number> {
    let value = number.as_f64().ok_or(BridgeError::Number)?;
    let shortest = Number::from_f64(value).ok_or(BridgeError::Number)?;
    let text = shortest.as_str();
    if let Some((digits, power)) = text.split_once('e') {
        let power: i32 = power.parse().map_err(|_| BridgeError::Number)?;
        return Ok(format!("{digits}e{power:+03}").parse()?);
    }
    if value != 0.0 && value.abs() < 1e-4 {
        let sign = if value.is_sign_negative() { "-" } else { "" };
        let fraction = text
            .trim_start_matches('-')
            .strip_prefix("0.")
            .ok_or(BridgeError::Number)?;
        let digits = fraction.trim_start_matches('0');
        let power = fraction.len() - digits.len() + 1;
        let (first, rest) = digits.split_at(1);
        let point = if rest.is_empty() { "" } else { "." };
        return Ok(format!("{sign}{first}{point}{rest}e-{power:02}").parse()?);
    }
    Ok(shortest)
}
