use serde_json::{json, Value};
use std::io::{Cursor, Read};
use variant1_kernel_supervisor::bridge::{
    Bridge, BridgeError, DEFAULT_MAX_FRAME_BYTES, HANDSHAKE, SCHEMA,
};

fn sample() -> Value {
    json!({
        "schema": SCHEMA, "nonce":"nonce", "generation":7,
        "request_id":"req", "op":"handshake", "handshake":HANDSHAKE,
    })
}

fn codec() -> Bridge<'static> {
    Bridge::new(b"test", "nonce", 7, 1024).unwrap()
}

fn frame(body: &[u8]) -> Vec<u8> {
    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(body);
    bytes
}

#[test]
fn python_bridge_fixtures_round_trip_byte_for_byte() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../backend/tests/fixtures/kernel_protocol.json"
    ))
    .unwrap();
    let bridge = &fixtures["bridge"];
    let key = bridge["key_utf8"].as_str().unwrap().as_bytes();
    let nonce = bridge["nonce"].as_str().unwrap();
    let codec = Bridge::new(key, nonce, 7, DEFAULT_MAX_FRAME_BYTES).unwrap();
    for case in bridge["frames"].as_array().unwrap() {
        let bytes = frame(case["body_utf8"].as_str().unwrap().as_bytes());
        assert_eq!(case["prefix_hex"], format!("{:08x}", bytes.len() - 4));
        let mut wanted: Value = serde_json::from_slice(&bytes[4..]).unwrap();
        wanted.as_object_mut().unwrap().remove("mac");
        let mut stream = bytes.as_slice();
        let received = codec
            .read(&mut stream, wanted["request_id"].as_str())
            .unwrap();
        assert!(stream.is_empty());
        assert_eq!(received, wanted);
        assert_eq!(codec.encode(received).unwrap(), bytes);
    }
}

#[test]
fn canonical_json_matches_python_float_thresholds_ties_and_large_integers() {
    let mut payload = sample();
    payload["values"] = serde_json::from_str(
        "[-0,0.0,-0.0,1.00,1e-4,1e-5,-1.2345678901234567e-05,1.25E-6,1e-7,1e+15,1e+16,5e-324,1.7976931348623157e+308,18446744073709551617000,1424953923781206.25]"
    ).unwrap();
    let raw = codec().encode(payload).unwrap();
    let got = codec().read(&mut raw.as_slice(), None).unwrap();
    assert_eq!(got["values"].to_string(),
        "[0,0.0,-0.0,1.0,0.0001,1e-05,-1.2345678901234568e-05,1.25e-06,1e-07,1000000000000000.0,1e+16,5e-324,1.7976931348623157e+308,18446744073709551617000,1424953923781206.2]");
    let mut invalid = sample();
    invalid["value"] = serde_json::from_str("1e999").unwrap();
    assert!(matches!(codec().encode(invalid), Err(BridgeError::Number)));
}

#[test]
fn reject_wrong_secrets_altered_content_and_unrelated_responses() {
    let raw = codec().encode(sample()).unwrap();
    let read = |key: &[u8], nonce: &str, generation, request: &str| {
        Bridge::new(key, nonce, generation, 1024)?.read(&mut raw.as_slice(), Some(request))
    };
    assert!(matches!(
        read(b"", "nonce", 7, "req"),
        Err(BridgeError::Configuration)
    ));
    assert!(matches!(
        read(b"wrong", "nonce", 7, "req"),
        Err(BridgeError::Authentication)
    ));
    assert!(matches!(
        read(b"test", "stale", 7, "req"),
        Err(BridgeError::Generation)
    ));
    assert!(matches!(
        read(b"test", "nonce", 8, "req"),
        Err(BridgeError::Generation)
    ));
    assert!(matches!(
        read(b"test", "nonce", 7, "other"),
        Err(BridgeError::Request)
    ));
    for (field, value) in [("mac", "bad"), ("request_id", "other")] {
        let mut tampered: Value = serde_json::from_slice(&raw[4..]).unwrap();
        tampered[field] = json!(value);
        let bytes = frame(&serde_json::to_vec(&tampered).unwrap());
        assert!(matches!(
            codec().read(&mut bytes.as_slice(), None),
            Err(BridgeError::Authentication)
        ));
    }
    for field in ["schema", "handshake"] {
        let mut invalid = sample();
        invalid[field] = json!("invalid");
        assert!(matches!(codec().encode(invalid), Err(BridgeError::Schema)));
    }
}

#[test]
fn limit_counts_utf8_and_signature_and_excludes_the_length_prefix() {
    let mut payload = sample();
    payload["data"] = json!("🌏".repeat(128));
    let room = 1024 - (codec().encode(payload.clone()).unwrap().len() - 4);
    payload["data"] = json!(format!("{}{}", "🌏".repeat(128), "a".repeat(room)));
    let raw = codec().encode(payload.clone()).unwrap();
    assert_eq!(raw.len(), 1028);
    let frames = [raw.as_slice(), &raw].concat();
    let mut reader = frames.as_slice();
    assert_eq!(codec().read(&mut reader, None).unwrap(), payload);
    assert_eq!(reader, raw);
    payload["data"] = json!(format!("{}!", payload["data"].as_str().unwrap()));
    assert!(matches!(codec().encode(payload), Err(BridgeError::Length)));
}

#[test]
fn reject_truncated_and_oversized_frames_before_consuming_the_next_body() {
    let mut oversized = sample();
    oversized["data"] = json!("🌏".repeat(256));
    assert!(matches!(
        codec().encode(oversized),
        Err(BridgeError::Length)
    ));
    for length in [0, 1025, u32::MAX] {
        let mut data = Cursor::new(length.to_be_bytes()).chain(Cursor::new(b"unread"));
        assert!(matches!(
            codec().read(&mut data, None),
            Err(BridgeError::Length)
        ));
        assert_eq!(data.get_ref().1.position(), 0);
    }
    let raw = codec().encode(sample()).unwrap();
    for size in [0, 3, 4, raw.len() - 1] {
        assert!(matches!(
            codec().read(&mut &raw[..size], None),
            Err(BridgeError::Io(_))
        ));
    }
    for data in [b"[]".as_slice(), b"{}", &[0xff], b"{"] {
        assert!(codec().read(&mut frame(data).as_slice(), None).is_err());
    }
}
