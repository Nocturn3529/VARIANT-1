use std::io::{self, Read, Write};

use hmac::{Hmac, Mac};
use serde_json::{Number, Value};
use sha2::Sha256;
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

    pub fn encode(&self, mut payload: Value) -> Result<Vec<u8>> {
        let object = payload.as_object_mut().ok_or(BridgeError::Object)?;
        object.remove("mac");
        self.check_identity(&payload, None)?;
        let tag = self.mac(&mut payload)?.finalize().into_bytes();
        payload["mac"] = Value::String(format!("{tag:x}"));
        payload
            .as_object_mut()
            .ok_or(BridgeError::Object)?
            .sort_keys();
        let mut frame = self.serialize(&payload)?;
        let size = (frame.len() - 4) as u32;
        frame[..4].copy_from_slice(&size.to_be_bytes());
        Ok(frame)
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
        let mut payload: Value = serde_json::from_slice(&bytes)?;
        let object = payload.as_object_mut().ok_or(BridgeError::Object)?;
        let mac = object.remove("mac").ok_or(BridgeError::Authentication)?;
        let tag = decode_mac(mac.as_str().ok_or(BridgeError::Authentication)?)?;
        self.mac(&mut payload)?
            .verify_slice(&tag)
            .map_err(|_| BridgeError::Authentication)?;
        self.check_identity(&payload, expected_request_id)?;
        Ok(payload)
    }

    fn serialize(&self, payload: &Value) -> Result<Vec<u8>> {
        let mut buf = FrameBuffer {
            bytes: vec![0; 4],
            remaining: self.limit,
        };
        if let Err(e) = serde_json::to_writer(&mut buf, payload) {
            if e.io_error_kind() == Some(io::ErrorKind::WriteZero) {
                return Err(BridgeError::Length);
            }
            return Err(e.into());
        }
        Ok(buf.bytes)
    }

    fn mac(&self, payload: &mut Value) -> Result<Hmac<Sha256>> {
        canonicalize(payload)?;
        let mut mac = self.key.clone();
        mac.update(&self.serialize(payload)?[4..]);
        Ok(mac)
    }

    fn check_identity(&self, payload: &Value, expected_request_id: Option<&str>) -> Result<()> {
        if payload["schema"] != SCHEMA
            || (payload["op"] == "handshake" && payload["handshake"] != HANDSHAKE)
        {
            return Err(BridgeError::Schema);
        }
        if payload["nonce"] != self.nonce || payload["generation"].as_u64() != Some(self.generation)
        {
            return Err(BridgeError::Generation);
        }
        let id = payload["request_id"].as_str().ok_or(BridgeError::Request)?;
        if id.is_empty() || id.chars().count() > 160 || expected_request_id.is_some_and(|s| id != s)
        {
            return Err(BridgeError::Request);
        }
        Ok(())
    }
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

fn canonicalize(value: &mut Value) -> Result<()> {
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
