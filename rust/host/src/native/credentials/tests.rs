use super::*;
use std::fs;
use tempfile::{tempdir, TempDir};

const SECRET: &str = "synthetic-private-for-model-edit";
const DEST: &str = "https://api.openai.com/v1";

struct Harness {
    _tmp: TempDir,
    store: CredentialStore,
    document: Value,
}

impl Harness {
    fn new() -> Result<Self> {
        let tmp = tempdir()?;
        let key = tmp.path().join("key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&key)?
                .write_all(fernet::Fernet::generate_key().as_bytes())?;
        }
        #[cfg(windows)]
        fs::write(&key, "test marker")?;
        let store = CredentialStore::open(&key)?;
        Ok(Self {
            _tmp: tmp,
            store,
            document: json!({"cloud":{"provider":"openai","model":"gpt-4o","keys":{},"credential_pools":{}}}),
        })
    }
    fn change(&mut self, operation: &str, mut msg: Value) -> Result<(Value, Value)> {
        msg["type"] = format!("cloud:credential:{operation}").into();
        if msg.get("provider").is_none() {
            msg["provider"] = "openai".into();
        }
        let req = Request::new(&msg);
        let mut next = self.document.clone();
        let reply = pool::edit(&mut next, &req, &req.change(&msg)?, &self.store)?;
        assert!(!next.to_string().contains(SECRET));
        for item in [&reply.0, &reply.1] {
            let text = item.to_string();
            for marker in [SECRET, "fernet:", "dpapi:", "plain:"] {
                assert!(!text.contains(marker));
            }
        }
        self.document = next;
        Ok(reply)
    }
}

#[test]
fn legacy_edit_preserves_ciphertext_and_public_rows_drop_sensitive_fields() -> Result<()> {
    let mut h = Harness::new()?;
    let sealed = h.store.seal(SECRET)?;
    h.document["cloud"]["keys"]["openai"] = sealed.encoded().into();
    let view = pool::snapshot(&h.document, "openai", "query")?;
    assert_eq!(view["items"][0]["source"], "legacy");
    assert_eq!(view["items"][0]["priority"], -1000);
    let (_, view) = h.change(
        "enable",
        json!({"credential_id":"legacy-primary","enabled":false}),
    )?;
    assert_eq!(view["items"][0]["enabled"], false);
    assert!(h.document["cloud"]["keys"]["openai"].is_null());
    let stored = &mut h.document["cloud"]["credential_pools"]["openai"][0];
    assert_eq!(stored["secret"], sealed.encoded());
    stored["label"] = sealed.encoded().into();
    stored["last_error"] = "Bearer sensitive".into();
    stored["status"] = "private failure".into();
    let (_, view) = h.change(
        "enable",
        json!({"credential_id":"legacy-primary","enabled":true}),
    )?;
    assert_eq!(view["items"][0]["label"], "Credential");
    assert_eq!(view["items"][0]["last_error"], "");
    assert_eq!(view["items"][0]["status"], "ready");
    let (_, view) = h.change("remove", json!({"credential_id":"legacy-primary"}))?;
    assert_eq!(view["items"], json!([]));
    assert_eq!(view["revision"], 3);
    Ok(())
}

#[test]
fn known_providers_only_reject_overrides_and_ambiguous_secret_changes() -> Result<()> {
    let mut h = Harness::new()?;
    for bad in [
        json!({"provider":"service-tts-openai","key":SECRET}),
        json!({"provider":"custom-absent","key":SECRET}),
        json!({"provider":"unknown","key":SECRET}),
        json!({"request_id":SECRET,"key":SECRET}),
        json!({"label":SECRET,"key":SECRET}),
        json!({"key":SECRET,"secret":"other"}),
        json!({"key":SECRET,"base_url":"https://other.invalid"}),
        json!({"key":SECRET,"session_id":"not-allowed"}),
        json!({"key":SECRET,"expected_revision":3}),
        json!({"key":SECRET,"priority":-10001}),
    ] {
        assert!(h.change("add", bad).is_err());
    }
    for base in [
        "https://other.invalid/v1",
        "https://api.openai.com/v1?query=1",
        "http://127.0.0.1:9156/v1",
    ] {
        h.document["cloud"]["provider_options"]["openai"] = json!({"base_url":base});
        assert!(h.change("set", json!({"key":SECRET})).is_err());
    }
    let base = "http://127.0.0.1:9156/v1";
    let (ack, _) = h.change("add", json!({"key":SECRET,"base_url":base}))?;
    assert_eq!(ack["credential"]["base_url"], base);
    assert_eq!(ack["revision"], 1);
    Ok(())
}

#[test]
fn replacement_round_robin_and_revocation_use_one_provider_revision() -> Result<()> {
    let mut h = Harness::new()?;
    h.document["cloud"]["keys"]["other"] = "untouched".into();
    let (ack, _) = h.change("set", json!({"secret":SECRET,"provider":"OpenAI"}))?;
    assert_eq!(ack["provider"], "openai");
    let (added, view) = h.change("add", json!({"key":SECRET,"expected_revision":1}))?;
    assert_eq!(added["credential"]["priority"], 1);
    assert_eq!(view["items"][0]["base_url"], DEST);
    let id = &added["credential"]["id"];
    let (_, view) = h.change("priority:set", json!({"credential_id":id,"priority":-900}))?;
    assert_eq!(view["items"][1]["priority"], -900);
    let (_, view) = h.change("strategy:set", json!({"strategy":"round_robin"}))?;
    assert_eq!(view["strategy"], "round_robin");
    assert!(h
        .change("enable", json!({"credential_id":id,"enabled":0}))
        .is_err());
    assert!(h
        .change("remove", json!({"credential_id":"missing"}))
        .is_err());
    let (_, view) = h.change("clear", json!({"expected_revision":4}))?;
    assert_eq!(view["revision"], 5);
    assert_eq!(view["items"], json!([]));
    assert_eq!(h.document["cloud"]["keys"]["other"], "untouched");
    let (_, view) = h.change("clear", json!({}))?;
    assert_eq!(view["revision"], 5);
    Ok(())
}

#[test]
fn displayed_validity_agrees_with_the_model_pool_at_whole_second_boundaries() -> Result<()> {
    use variant1_host::credentials::CredentialPools;
    let mut h = Harness::new()?;
    let token = h.store.seal(SECRET)?;
    let config = &mut h.document["cloud"];
    config["credential_pools"]["openai"] = json!([
        {"id":"past","secret":token.encoded(),"expires_at":1.5,"status":"ready"},
        {"id":"future","secret":token.encoded(),"expires_at":5000000000u64},
        {"id":"cool","secret":token.encoded(),"cooldown_until":5000000000.1},
        {"id":"disabled","secret":token.encoded(),"enabled":false,"status":"ready"},
        {"id":"elapsed","secret":token.encoded(),"cooldown_until":1,"status":"cooldown"}
    ]);
    let view = pool::snapshot(&h.document, "openai", "test")?;
    let rows = view["items"].as_array().unwrap();
    assert_eq!(
        rows.iter().map(|v| field(v, "status")).collect::<Vec<_>>(),
        ["expired", "ready", "cooldown", "ready", "ready"]
    );
    assert_eq!(rows[2]["cooldown_until"], 5000000001u64);
    assert_eq!(rows[3]["enabled"], false);
    let pools = CredentialPools::from_settings(&h.document, h.store)?;
    assert_eq!(pools.summary("openai", 1)?.eligible, 2);
    assert_eq!(pools.summary("openai", 5000000000)?.eligible, 1);
    assert_eq!(pools.summary("openai", 5000000001)?.eligible, 2);
    let mut invalid = h.document.clone();
    invalid["cloud"]["credential_pools"]["openai"][0]["expires_at"] = "invalid".into();
    assert_eq!(
        pool::snapshot(&invalid, "openai", "test")?["items"][0]["status"],
        "invalid"
    );
    Ok(())
}
