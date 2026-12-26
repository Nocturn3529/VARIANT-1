mod workspace;
mod xai;

use super::*;
use crate::models::{ChatOptions, ModelCatalog};
use serde_json::json;
use std::collections::BTreeMap;

const PROVIDER: &str = "minimax-oauth";
const CHINA: &str = "minimax-oauth-cn";
const MODEL: &str = "MiniMax-M2.7";
const ACCESS: &str = "offline-authentication-fixture";
const REFRESH: &str = "offline-refresh-fixture";

struct Fixture {
    _root: tempfile::TempDir,
    selector: PathBuf,
    config: Value,
}

impl Fixture {
    fn new(provider: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-only.key");
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            writeln!(file, "{}", fernet::Fernet::generate_key()).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(&path, b"synthetic fixture").unwrap();
        let selector = path.canonicalize().unwrap();
        let store = CredentialStore::open(&selector).unwrap();
        let config = json!({
            "mode":"cloud",
            "cloud":{
                "provider":provider,
                "oauth":{(provider):{
                    "client_id":"78257093-7e40-4613-99e0-527b14b39113",
                    "token_type":"Bearer","scope":"group_id profile model.completion",
                    "auth_flow":"user_code_pkce","managed_external":false,"provider":provider,
                    "access_token":store.seal(ACCESS).unwrap().encoded(),
                    "refresh_token":store.seal(REFRESH).unwrap().encoded(),
                    "expires_at":now().unwrap()+3600
                }}
            }
        });
        Self {
            _root: dir,
            selector,
            config,
        }
    }

    fn access(&self) -> ModelAccess {
        ModelAccess::open(&self.config, &self.selector)
            .unwrap()
            .inspect_fixture()
    }
}

fn route(provider: &str, model: &str) -> Value {
    json!({"mode":"cloud","provider":provider,"model":model})
}

#[test]
fn managed_regional_profiles_require_an_exact_one_use_grant() {
    for (provider, base, name) in [
        (
            PROVIDER,
            "https://api.minimax.io/anthropic",
            "MiniMax (OAuth)",
        ),
        (
            CHINA,
            "https://api.minimaxi.com/anthropic",
            "MiniMax China (OAuth)",
        ),
    ] {
        let fixture = Fixture::new(provider);
        let settings = &fixture.config;
        let access = fixture.access();
        assert!(ChatProfile::subscription_providers().any(|p| p == provider));
        assert_eq!(ChatProfile::subscription_name(provider), Some(name));
        assert_eq!(ChatProfile::subscription_base(provider), Some(base));
        assert_eq!(ChatProfile::subscription_default(provider), Some(MODEL));
        assert!(!ChatProfile::builtin_providers().any(|p| p == provider));
        assert!(ChatProfile::builtin_base(provider).is_none());
        assert!(ChatProfile::builtin_name(provider).is_none());
        assert!(ChatProfile::builtin(provider, MODEL).is_err());
        assert!(ChatProfile::builtin_loopback(provider, MODEL, "http://127.0.0.1:1770").is_err());
        assert!(
            ModelAccess::builtin_discovery(settings, Some(&fixture.selector), provider).is_err()
        );
        assert!(!ModelAccess::permits_shared_key(&json!({}), provider));
        assert!(!ModelAccess::permits_shared_key(
            &json!({}),
            &provider.to_ascii_uppercase().replace('-', "_")
        ));
        assert!(ModelCatalog::from_settings(settings).unwrap().is_empty());
        let catalog = access.catalog(settings).unwrap();
        assert_eq!(catalog.default, route(provider, MODEL));
        assert_eq!(catalog.providers[0]["name"], name);
        let pending = catalog.profile_for(&catalog.default).unwrap();
        assert_eq!(pending.endpoint(), Endpoint::Anthropic);
        assert_eq!(pending.adapter(), "anthropic.messages");
        assert_eq!(pending.base_url(), base);
        assert_eq!(pending.url(), format!("{base}/v1/messages"));
        assert!(pending.needs_credential());
        assert!(pending.clone().with_api_key("bypass").is_err());
        let history = [json!({"role":"user","content":"hello"})];
        assert!(pending.prepare(&history, &ChatOptions::default()).is_err());
        let authenticated = access
            .authenticate(settings, &catalog.default, pending, "fixture")
            .unwrap();
        let request = authenticated
            .prepare(&history, &ChatOptions::default())
            .unwrap();
        assert_eq!(request.url, format!("{base}/v1/messages"));
        assert_eq!(request.headers["anthropic-version"], "2023-06-01");
        assert_eq!(request.headers["x-api-key"], ACCESS);
        assert!(request.headers["x-api-key"].is_sensitive());
        assert!(!request.headers.contains_key("authorization"));
        assert_eq!(request.payload["model"], MODEL);
        let visible = format!(
            "{}{}{}{:?}",
            catalog.providers, catalog.default, request.payload, request.headers
        );
        for marker in [ACCESS, REFRESH, "user_code_pkce", "fernet:", "dpapi:"] {
            assert!(!visible.contains(marker));
        }
        let permit = authenticated.grant.as_ref().unwrap();
        assert!(!permit.consume(None));
        assert!(!permit.consume(Some(&Arc::downgrade(&fixture.access().identity))));
        let owner = Arc::downgrade(&access.identity);
        assert!(permit.consume(Some(&owner)));
        assert!(!permit.clone().consume(Some(&owner)));
        let discovery = access.subscription_discovery(settings, provider).unwrap();
        let permit = discovery.grant.unwrap();
        assert!(permit.consume_discovery());
        assert!(!permit.consume_discovery());
    }
}

#[test]
fn expired_or_refresh_only_accounts_need_a_fresh_authenticated_generation() {
    let mut fixture = Fixture::new(PROVIDER);
    let record = &mut fixture.config["cloud"]["oauth"][PROVIDER];
    record["expires_at"] = json!(now().unwrap() - 10);
    for access_missing in [false, true] {
        if access_missing {
            fixture.config["cloud"]["oauth"][PROVIDER]
                .as_object_mut()
                .unwrap()
                .remove("access_token");
        }
        let access = fixture.access();
        let catalog = access.catalog(&fixture.config).unwrap();
        assert_eq!(catalog.default, route(PROVIDER, MODEL));
        let pending = catalog.profile_for(&catalog.default).unwrap();
        assert!(access
            .authenticate(&fixture.config, &catalog.default, pending, "fixture")
            .is_err());
        assert!(access
            .subscription_discovery(&fixture.config, PROVIDER)
            .is_err());
    }
    fixture.config["cloud"]["oauth"][PROVIDER]
        .as_object_mut()
        .unwrap()
        .remove("refresh_token");
    assert!(fixture
        .access()
        .catalog(&fixture.config)
        .unwrap()
        .is_empty());
}

#[test]
fn settings_and_account_changes_fence_old_routes_but_refresh_keeps_wire_identity() {
    let fixture = Fixture::new(PROVIDER);
    let access = fixture.access();
    let selected = route(PROVIDER, MODEL);
    let pending = access
        .catalog(&fixture.config)
        .unwrap()
        .profile_for(&selected)
        .unwrap();
    let original = pending.wire_identity(PROVIDER, "");
    assert_eq!(original, pending.wire_identity(PROVIDER, "forged-account"));
    let principal =
        subscription::principal(PROVIDER, &fixture.config["cloud"]["oauth"][PROVIDER]).unwrap();
    assert_ne!(original, principal);
    let bound = access
        .authenticate(&fixture.config, &selected, pending.clone(), "chat")
        .unwrap();
    assert_eq!(bound.wire_identity(PROVIDER, "ignored"), original);
    let store = CredentialStore::open(&fixture.selector).unwrap();
    let mut refreshed = fixture.config.clone();
    let row = &mut refreshed["cloud"]["oauth"][PROVIDER];
    row["native_login"] = json!(principal);
    row["access_token"] = json!(store.seal("updated-access").unwrap().encoded());
    row["refresh_token"] = json!(store.seal("updated-refresh").unwrap().encoded());
    assert!(access
        .authenticate(&refreshed, &selected, pending.clone(), "chat")
        .is_err());
    assert!(access.subscription_discovery(&refreshed, PROVIDER).is_err());
    let next = ModelAccess::open(&refreshed, &fixture.selector)
        .unwrap()
        .inspect_fixture();
    assert!(next
        .authenticate(&refreshed, &selected, pending.clone(), "chat")
        .is_err());
    let profile = next
        .catalog(&refreshed)
        .unwrap()
        .profile_for(&selected)
        .unwrap();
    assert_eq!(profile.wire_identity(PROVIDER, ""), original);
    let auth = next
        .authenticate(&refreshed, &selected, profile, "chat")
        .unwrap();
    assert_eq!(auth.wire_identity(PROVIDER, ""), original);
    let mut login = refreshed.clone();
    login["cloud"]["oauth"][PROVIDER]["native_login"] = json!("b".repeat(64));
    let replacement = ModelAccess::open(&login, &fixture.selector)
        .unwrap()
        .inspect_fixture();
    let new_profile = replacement
        .catalog(&login)
        .unwrap()
        .profile_for(&selected)
        .unwrap();
    assert_ne!(new_profile.wire_identity(PROVIDER, ""), original);
    assert!(!new_profile
        .projection_route(PROVIDER, "")
        .to_string()
        .contains(&"b".repeat(64)));
    let api = ChatProfile::builtin("minimax", MODEL).unwrap();
    assert_ne!(
        api.wire_identity("minimax", "one"),
        api.wire_identity("minimax", "two")
    );
    assert_ne!(api.wire_identity("minimax", ""), original);
    let mut changed = fixture.config.clone();
    changed["cloud"]["provider_options"][PROVIDER]["discover_models"] = json!(false);
    assert!(access
        .authenticate(&changed, &selected, pending, "chat")
        .is_err());
}

#[test]
fn model_checks_preserve_manual_limits_enabled_discovery_and_denials() {
    let mut fixture = Fixture::new(PROVIDER);
    let settings = &mut fixture.config;
    settings["cloud"]["provider_options"][PROVIDER] = json!({"enabled":true,"discover_models":true,
        "context_windows":{(MODEL):65536}});
    settings["action_surface"]["support_matrix"] = json!([
        {"profile":"trusted-local.v1","provider":PROVIDER,"model":"denied","adapter":"anthropic.*","status":"revoked"}
    ]);
    let discovered = BTreeMap::from([(
        PROVIDER.to_owned(),
        vec![
            json!({"id":MODEL,"context_length":123456}),
            json!({"id":"live","context_window":10000}),
            json!({"id":"denied","api_key":"ignored","base_url":"ignored"}),
        ],
    )]);
    let access = ModelAccess::open(settings, &fixture.selector).unwrap();
    let catalog = ModelCatalog::with_discovered(settings, Some(&access), &discovered).unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(
        catalog.resolve(&route(PROVIDER, MODEL)).unwrap().limit,
        Some(65536)
    );
    assert_eq!(
        catalog.resolve(&route(PROVIDER, "live")).unwrap().limit,
        Some(10000)
    );
    assert!(catalog.resolve(&route(PROVIDER, "denied")).is_none());
    settings["cloud"]["provider_options"][PROVIDER]["discover_models"] = json!(false);
    let access = ModelAccess::open(settings, &fixture.selector).unwrap();
    assert!(access.subscription_discovery(settings, PROVIDER).is_err());
    assert_eq!(
        ModelCatalog::with_discovered(settings, Some(&access), &discovered)
            .unwrap()
            .len(),
        1
    );
    settings["cloud"]["provider_options"][PROVIDER] = json!({"models":["live",MODEL]});
    settings["cloud"][format!("{PROVIDER}_model")] = json!("live");
    let selected = ModelAccess::open(settings, &fixture.selector)
        .unwrap()
        .catalog(settings)
        .unwrap();
    assert_eq!(selected.default, route(PROVIDER, "live"));
    settings["action_surface"]["support_matrix"][0]["model"] = json!("*");
    let refused = ModelAccess::open(settings, &fixture.selector).unwrap();
    assert!(refused.catalog(settings).unwrap().is_empty());
}

#[test]
fn invalid_accounts_mixed_credentials_and_override_paths_are_rejected() {
    let fixture = Fixture::new(PROVIDER);
    let refused = |settings: &Value| {
        let access = ModelAccess::open(settings, &fixture.selector).unwrap();
        assert!(access.catalog(settings).unwrap().is_empty());
        assert!(access.subscription_discovery(settings, PROVIDER).is_err());
    };
    for options in [
        json!({"enabled":false}),
        json!({"synthetic_auth":true,"base_url":"http://127.0.0.1:1771"}),
        json!({"base_url":ChatProfile::subscription_base(CHINA)}),
        json!({"profile":{}}),
        json!({"api_key":"synthetic"}),
        json!({"discover_models":"yes"}),
    ] {
        let mut settings = fixture.config.clone();
        settings["cloud"]["provider_options"][PROVIDER] = options;
        refused(&settings);
    }
    for (field, value) in [
        ("client_id", json!("unmanaged")),
        ("provider", json!(CHINA)),
        ("managed_external", json!(true)),
        ("scope", json!("other")),
        ("native_login", json!("A".repeat(64))),
        ("auth_flow", json!("manual")),
    ] {
        let mut settings = fixture.config.clone();
        settings["cloud"]["oauth"][PROVIDER][field] = value;
        refused(&settings);
    }
    for (field, value) in [
        ("keys", json!("synthetic")),
        ("credential_pools", json!([])),
    ] {
        let mut settings = fixture.config.clone();
        settings["cloud"][field][PROVIDER] = value;
        refused(&settings);
    }
}

#[test]
fn wrong_region_selector_loss_expiration_and_retirement_block_dispatch() {
    let fixture = Fixture::new(PROVIDER);
    let access = fixture.access();
    let selected = route(PROVIDER, MODEL);
    let pending = access
        .catalog(&fixture.config)
        .unwrap()
        .profile_for(&selected)
        .unwrap();
    assert!(access
        .subscription_discovery(&fixture.config, CHINA)
        .is_err());
    for field in ["account_id", "credential_id", "provider"] {
        let mut wrong = selected.clone();
        wrong[field] = json!(CHINA);
        assert!(access
            .authenticate(&fixture.config, &wrong, pending.clone(), "chat")
            .is_err());
    }
    let mut tampered = pending.clone();
    tampered.url = "https://api.minimaxi.com/anthropic/v1/messages".into();
    assert!(access
        .authenticate(&fixture.config, &selected, tampered, "chat")
        .is_err());
    let owner = Arc::downgrade(&access.identity);
    let permit = access
        .authenticate(&fixture.config, &selected, pending.clone(), "chat")
        .unwrap()
        .grant
        .unwrap();
    let mut expired = permit.clone();
    expired.subscription.as_mut().unwrap().expires_at = 1;
    assert!(!expired.consume(Some(&owner)));
    let discovery = access
        .subscription_discovery(&fixture.config, PROVIDER)
        .unwrap();
    access.retire();
    assert!(!permit.consume(Some(&owner)));
    assert!(!discovery.grant.unwrap().consume_discovery());
    let access = fixture.access();
    let discovery = access
        .subscription_discovery(&fixture.config, PROVIDER)
        .unwrap();
    std::fs::remove_file(&fixture.selector).unwrap();
    assert!(!discovery.grant.unwrap().consume_discovery());
    assert!(access
        .subscription_discovery(&fixture.config, PROVIDER)
        .is_err());
    assert!(access.catalog(&fixture.config).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn replacing_a_vault_with_a_valid_foreign_key_retires_prepared_dispatch() {
    let fixture = Fixture::new(PROVIDER);
    let access = fixture.access();
    let selected = route(PROVIDER, MODEL);
    let pending = access
        .catalog(&fixture.config)
        .unwrap()
        .profile_for(&selected)
        .unwrap();
    let permit = access
        .authenticate(&fixture.config, &selected, pending, "fixture-turn")
        .unwrap()
        .grant
        .unwrap();
    let discovery = access
        .subscription_discovery(&fixture.config, PROVIDER)
        .unwrap();
    std::fs::write(&fixture.selector, fernet::Fernet::generate_key()).unwrap();
    assert!(CredentialStore::open(&fixture.selector).is_ok());
    assert!(!permit.consume(Some(&Arc::downgrade(&access.identity))));
    assert!(!discovery.grant.unwrap().consume_discovery());
}
