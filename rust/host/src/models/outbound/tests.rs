use super::*;
use crate::models::ChatOptions;
use serde_json::json;

fn profile() -> ChatProfile {
    ChatProfile::responses("http://127.0.0.1:1", "fixture-model").unwrap()
}

fn projection(profile: &ChatProfile, text: &str) -> Result<String, ResponseError> {
    let history = [json!({"role":"user","content":text})];
    let original = history.clone();
    let body = profile
        .prepare(&history, &ChatOptions::default())?
        .payload
        .to_string();
    assert_eq!(history, original);
    Ok(body)
}

#[cfg(unix)]
fn vault(path: &Path) -> CredentialStore {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
    drop(file);
    CredentialStore::open(path).unwrap()
}

#[cfg(unix)]
#[test]
fn separate_stores_scrub_every_managed_pool_without_changing_the_source() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models.key");
    let services = root.path().join("services.key");
    let model = vault(&models);
    let service = vault(&services);
    let seal = |store: &CredentialStore, text: &str| store.seal(text).unwrap().encoded().to_owned();
    let settings = json!({"cloud":{
        "keys":{"legacy":seal(&model,"old-protected")},
        "credential_pools":{
            "custom-device":[{"secret":seal(&model,"disabled-protected"),"enabled":false}],
            "service-web-lookup":[{"secret":seal(&service,"lookup-protected")}]
        },
        "oauth":{"example":{
            "access_token":seal(&model,"auth-protected"),
            "refresh_token":seal(&model,"renewal-protected"),
            "client_secret":seal(&model,"client-protected")
        }}
    }});
    let resolver: CredentialResolver =
        Arc::new(|name| Ok(Some(Zeroizing::new(format!("chat-{name}-protected")))));
    let client = profile()
        .with_cloud_checks(&settings, Some(&models), Some(&services), Some(&resolver))
        .unwrap();
    let copy=projection(&client,"all old-protected disabled-protected lookup-protected auth-protected renewal-protected client-protected chat-discord-protected chat-telegram-protected").unwrap();
    assert!(!copy.contains("protected"));
    assert_eq!(copy.matches("{{VARIANT1_SECRET:").count(), 8);
    assert!(!copy.contains("custom-device") && !copy.contains("service-web-lookup"));
    assert!(matches!(
        profile().with_cloud_checks(&settings, Some(&services), Some(&models), None),
        Err(ResponseError::SecretEgress)
    ));
}

#[test]
fn an_unresolved_or_broken_activated_source_never_enters_an_error_or_request() {
    let resolver: CredentialResolver = Arc::new(|_| anyhow::bail!("synthetic-private-material"));
    let Err(error) = profile().with_cloud_checks(&json!({}), None, None, Some(&resolver)) else {
        panic!()
    };
    assert_eq!(error, BLOCKED);
    assert!(!error.to_string().contains("synthetic"));
    let guarded = profile()
        .with_cloud_checks(&json!({}), None, None, None)
        .unwrap();
    assert!(matches!(
        projection(&guarded, "authorization: bearer synthetic-private-material"),
        Err(ResponseError::SecretEgress)
    ));
    assert!(guarded
        .with_cloud_checks(&json!({}), None, None, None)
        .is_err());
}

#[test]
fn external_accounts_do_not_open_a_private_vault_or_activate_a_cli() {
    let raw = json!({"cloud":{"oauth":{"openai-codex":{"auth_flow":"codex_cli","managed_external":true,
        "access_token":"fernet:synthetic-unusable"}}}});
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("absent.key");
    let guarded = profile()
        .with_cloud_checks(&raw, Some(&key), None, None)
        .unwrap();
    assert!(projection(&guarded, "short public text")
        .unwrap()
        .contains("short public text"));
    assert!(!key.exists());
}

#[test]
fn exact_match_against_a_control_field_must_not_retarget_the_model() {
    let settings = json!({"cloud":{"keys":{"legacy":"plain:fixture-model"}}});
    let guarded = profile()
        .with_cloud_checks(&settings, None, None, None)
        .unwrap();
    assert!(matches!(
        projection(&guarded, "short"),
        Err(ResponseError::SecretEgress)
    ));
}
