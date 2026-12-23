use anyhow::Result;
use serde_json::{json, Value};
use std::{fs, path::Path, sync::Arc};
use tempfile::tempdir;
use variant1_host::{
    credentials::CredentialStore,
    gateway::{Gateway, MessagingCredentials},
};

const MARKER: &str = "local-only-fixture";
fn setup(path: &Path) -> Result<(Gateway, MessagingCredentials)> {
    let key = path.join("key");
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
    let service = MessagingCredentials::open(path, Arc::new(CredentialStore::open(&key)?))?;
    let gw = Gateway::open(path)?.with_credentials(service.operator())?;
    Ok((gw, service))
}

fn row<'a>(snapshot: &'a Value, adapter: &str) -> &'a Value {
    snapshot["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == adapter)
        .unwrap()
}

async fn request(gw: &Gateway, msg: Value) -> Vec<Value> {
    let replies = gw.handle(&msg, false).await.unwrap();
    assert!(!json!(replies).to_string().contains(MARKER));
    replies
}
async fn save(gw: &Gateway, adapter: &str, field: &str, id: &str) -> Value {
    let replies = request(
        gw,
        json!({"type":"messaging:credential:set","adapter":adapter,"field":field,
        "value":MARKER,"request_id":id}),
    )
    .await;
    assert_eq!(replies[0]["type"], "messaging:gateway");
    assert_eq!(
        replies[1],
        json!({"type":"messaging:write_result","operation":"messaging:credential:set",
        "adapter":adapter,"field":field,"request_id":id,"accepted":true,"error":""})
    );
    row(&replies[0], adapter).clone()
}

#[tokio::test]
async fn field_receipts_do_not_echo_credentials_or_conflate_configured_and_running() -> Result<()> {
    let dir = tempdir()?;
    let (gw, service) = setup(dir.path())?;
    assert!(!dir.path().join("config").exists());
    let denied=gw.handle(&json!({"type":"messaging:credential:set","adapter":"telegram","token":MARKER,"request_id":"d"}),true).await.unwrap();
    assert_eq!(denied[0]["type"], "messaging:error");
    assert!(!dir.path().join("config").exists());
    let telegram=request(&gw,json!({"type":"messaging:credential:set","adapter":" TELEGRAM ","token":MARKER,"request_id":"m"})).await;
    let t = row(&telegram[0], "telegram");
    assert_eq!(t["configured_fields"], json!(["TELEGRAM_BOT_TOKEN"]));
    assert_eq!(t["configured"], true);
    assert_eq!(t["running"], false);
    assert_eq!(t["connected"], false);
    assert_eq!(t["credential_required"], true);
    assert_eq!(t["credential_configured"], true);
    assert_eq!(telegram[1]["field"], "");
    assert_eq!(telegram[1]["adapter"], "telegram");
    assert!(service.resolver()("telegram")?.is_some_and(|t| t.as_str() == MARKER));
    assert!(service.resolver()("slack").is_err());
    let partial = save(&gw, "slack", "SLACK_BOT_TOKEN", "one").await;
    assert_eq!(partial["credential_configured"], true);
    assert_eq!(partial["configured"], false);
    let full = save(&gw, "slack", "SLACK_APP_TOKEN", "two").await;
    assert_eq!(
        full["configured_fields"],
        json!(["SLACK_APP_TOKEN", "SLACK_BOT_TOKEN"])
    );
    assert_eq!(full["configured"], true);
    let reset=request(&gw,json!({"type":"messaging:credential:clear","adapter":"slack","field":"SLACK_BOT_TOKEN","request_id":"three"})).await;
    assert_eq!(
        reset[1],
        json!({"type":"messaging:write_result","operation":"messaging:credential:clear",
        "adapter":"slack","field":"SLACK_BOT_TOKEN","request_id":"three","accepted":true,"error":""})
    );
    assert_eq!(
        row(&reset[0], "slack")["configured_fields"],
        json!(["SLACK_APP_TOKEN"])
    );
    assert_eq!(row(&reset[0], "slack")["credential_configured"], false);
    let optional = save(&gw, "ntfy", "NTFY_TOKEN", "opt").await;
    assert_eq!(optional["credential_required"], false);
    assert_eq!(optional["credential_configured"], true);
    let path = dir.path().join("config/messaging_credentials.json");
    let data = fs::read_to_string(&path)?;
    assert!(!data.contains(MARKER));
    assert!(!dir.path().join("config/messaging.json").exists());
    assert!(!dir.path().join("config/messaging.sqlite3").exists());
    let body: Value = serde_json::from_str(&data)?;
    assert_eq!(body["version"], 2);
    let ciphertext = body["values"]["telegram"]["TELEGRAM_BOT_TOKEN"]
        .as_str()
        .unwrap();
    assert!(ciphertext.starts_with(if cfg!(windows) { "dpapi:" } else { "fernet:" }));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        fs::remove_file(dir.path().join("key"))?;
        assert!(service.resolver()("telegram").is_err());
        let state = request(&gw, json!({"type":"messaging:get"})).await;
        assert_eq!(
            row(&state[0], "telegram")["configured_fields"],
            json!(["TELEGRAM_BOT_TOKEN"])
        );
    }
    Ok(())
}

#[tokio::test]
async fn wrong_fields_and_malformed_requests_never_clear_all_or_disclose_credentials() -> Result<()>
{
    let dir = tempdir()?;
    let other = tempdir()?;
    let (gw, service) = setup(dir.path())?;
    assert!(Gateway::open(other.path())?
        .with_credentials(service.operator())
        .is_err());
    save(&gw, "discord", "DISCORD_BOT_TOKEN", "good").await;
    let path = dir.path().join("config/messaging_credentials.json");
    let original = fs::read(&path)?;
    for mut input in [
        json!({"type":"messaging:credential:clear","adapter":"discord","field":null}),
        json!({"type":"messaging:credential:clear","adapter":"discord","field":" "}),
        json!({"type":"messaging:credential:clear","adapter":"discord","field":"x"}),
        json!({"type":"messaging:credential:set","adapter":"discord","field":"DISCORD_PREFIX","value":MARKER}),
        json!({"type":"messaging:credential:set","adapter":"discord","field":"TELEGRAM_BOT_TOKEN","value":MARKER}),
        json!({"type":"messaging:credential:set","adapter":"discord","field":"DISCORD_BOT_TOKEN","value":" "}),
        json!({"type":"messaging:credential:set","adapter":"unknown","token":MARKER}),
    ] {
        input["request_id"] = "no".into();
        let result = request(&gw, input.clone()).await;
        assert_eq!(result[0]["accepted"], false);
        assert_eq!(result[0]["request_id"], "no");
        assert_eq!(result[0]["operation"], input["type"]);
        assert_eq!(
            result[0]["error"],
            "Could not save the messaging credential change."
        );
        assert_eq!(result[1]["credential_error"], result[0]["error"]);
        assert_eq!(fs::read(&path)?, original);
    }
    let result = request(
        &gw,
        json!({"type":"messaging:credential:clear","adapter":"discord","request_id":"clear"}),
    )
    .await;
    assert_eq!(result[1]["accepted"], true);
    assert!(service.list()?.is_empty());
    assert!(service.resolver()("discord")?.is_none());
    Ok(())
}

#[tokio::test]
async fn old_encrypted_tokens_upgrade_only_on_explicit_write_and_preserve_custom_fields(
) -> Result<()> {
    let dir = tempdir()?;
    let (gw, service) = setup(dir.path())?;
    let config = dir.path().join("config");
    fs::create_dir(&config)?;
    let path = config.join("messaging_credentials.json");
    let legacy = config.join("connector_auth.json");
    let ignored = json!({"telegram":{"token":MARKER}}).to_string();
    fs::write(&legacy, &ignored)?;
    assert!(service.list()?.is_empty());
    assert!(!path.exists());
    let store = CredentialStore::open(&dir.path().join("key"))?;
    let encrypted = store.seal(MARKER)?;
    let doc = json!({"tokens":{"discord":encrypted.encoded()},"custom":{"preserve":1}}).to_string();
    fs::write(&path, &doc)?;
    let state = request(&gw, json!({"type":"messaging:get"})).await;
    assert_eq!(
        row(&state[0], "discord")["configured_fields"],
        json!(["DISCORD_BOT_TOKEN"])
    );
    assert!(service.resolver()("discord")?.is_some_and(|t| t.as_str() == MARKER));
    assert_eq!(fs::read_to_string(&path)?, doc);
    let (a, b) = tokio::join!(
        save(&gw, "telegram", "TELEGRAM_BOT_TOKEN", "one"),
        save(&gw, "slack", "SLACK_APP_TOKEN", "two")
    );
    assert_eq!(a["configured"], true);
    assert_eq!(b["configured_fields"], json!(["SLACK_APP_TOKEN"]));
    let mut data: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(data["version"], 2);
    assert!(data.get("tokens").is_none());
    assert_eq!(
        data["values"]["discord"]["DISCORD_BOT_TOKEN"],
        encrypted.encoded()
    );
    data["values"]["discord"]["EXTRA_UNDECLARED"] = encrypted.encoded().into();
    data["values"]["custom"] = json!({"token":encrypted.encoded()});
    fs::write(&path, data.to_string())?;
    service.clear("discord", "")?;
    assert!(!service.list()?.contains_key("discord"));
    let next: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(
        next["values"]["discord"]["EXTRA_UNDECLARED"],
        encrypted.encoded()
    );
    assert_eq!(next["values"]["custom"], data["values"]["custom"]);
    assert_eq!(next["custom"], data["custom"]);
    assert_eq!(fs::read_to_string(legacy)?, ignored);
    Ok(())
}

#[tokio::test]
async fn corrupt_wrong_version_or_redirected_files_remain_untouched() -> Result<()> {
    let dir = tempdir()?;
    let (gw, service) = setup(dir.path())?;
    let config = dir.path().join("config");
    fs::create_dir(&config)?;
    let path = config.join("messaging_credentials.json");
    for raw in [
        "{".to_string(),
        json!({"version":3,"values":{}}).to_string(),
        json!({"version":2,"values":{},"tokens":{}}).to_string(),
        json!({"version":2,"values":{"discord":[]}}).to_string(),
    ] {
        fs::write(&path, &raw)?;
        let replies=request(&gw,json!({"type":"messaging:credential:set","adapter":"discord","token":MARKER,"request_id":"bad"})).await;
        assert_eq!(replies[0]["accepted"], false);
        assert!(replies[1]["credential_error"].is_string());
        assert_eq!(fs::read_to_string(&path)?, raw);
        assert!(service.resolver()("discord").is_err());
    }
    let plain = json!({"tokens":{"discord":format!("plain:{MARKER}")}}).to_string();
    fs::write(&path, &plain)?;
    assert!(service.resolver()("discord").is_err());
    assert!(service.set("telegram", "", MARKER).is_err());
    assert_eq!(fs::read_to_string(&path)?, plain);
    #[cfg(unix)]
    {
        let dest = dir.path().join("other");
        fs::rename(&path, &dest)?;
        std::os::unix::fs::symlink(&dest, &path)?;
        assert!(service.list().is_err());
        assert!(service.clear("discord", "").is_err());
        fs::remove_file(&path)?;
        fs::hard_link(&dest, &path)?;
        assert!(service.set("discord", "", MARKER).is_err());
        assert_eq!(fs::read_to_string(dest)?, plain);
    }
    Ok(())
}
