use super::*;

const GROK: &str = "grok-4.6";
const KEY: &str = "paid-key-synthetic-fixture";
const CLIENT: &str = "b1a00492-073a-47ea-816f-4c329264a828";

fn mixed(policy: &str) -> Fixture {
    let mut f = Fixture::new(XAI);
    let store = CredentialStore::open(&f.selector).unwrap();
    let cloud = &mut f.config["cloud"];
    cloud["model"] = GROK.into();
    cloud["xai_model"] = GROK.into();
    let row = &mut cloud["oauth"][XAI];
    row["client_id"] = CLIENT.into();
    row["auth_flow"] = "pkce".into();
    row["scope"] = "offline_access".into();
    row["expires_at"] = (now().unwrap() + 7_200).into();
    cloud["keys"] = json!({(XAI):store.seal(KEY).unwrap().encoded()});
    cloud["xai_credential_policy"] = policy.into();
    f.config["action_surface"] = json!({"support_matrix":[
        {"profile":"trusted-local.v1","provider":"xai","model":GROK,"adapter":"xai.responses","status":"qualified"},
        {"profile":"trusted-local.v1","provider":"xai","model":GROK,"adapter":"openai.chat_completions","status":"qualified"}
    ]});
    f
}

fn pending(f: &Fixture, access: &ModelAccess) -> ChatProfile {
    let catalog = access.catalog(&f.config).unwrap();
    assert_eq!(catalog.default["provider"], XAI);
    catalog.profile_for(&route(XAI, GROK)).unwrap()
}

#[test]
fn only_the_selected_authority_can_be_used_for_inference_or_listing() {
    for policy in [
        "subscription_first",
        "subscription_only",
        "try_both",
        "api_key_only",
    ] {
        let f = mixed(policy);
        let access = f.access();
        let paid = policy == "api_key_only";
        let profile = pending(&f, &access);
        let mut mismatch = if paid {
            ChatProfile::xai_subscription(GROK)
        } else {
            ChatProfile::builtin(XAI, GROK)
        }
        .unwrap();
        mismatch.grant = profile.grant.clone();
        let route = route(XAI, GROK);
        assert!(access
            .authenticate(&f.config, &route, mismatch, "one")
            .is_err());
        assert_eq!(
            ModelAccess::permits_shared_key(&f.config["cloud"], XAI),
            paid
        );
        assert_eq!(
            ModelAccess::builtin_discovery(&f.config, Some(&f.selector), XAI).is_ok(),
            paid
        );
        let listing = access.subscription_discovery(&f.config, XAI);
        if paid {
            assert!(listing.is_err());
        } else {
            let lease = listing.unwrap().grant.unwrap();
            assert!(lease.consume_discovery());
            assert!(!lease.consume_discovery());
        }
        let profile = access
            .authenticate(&f.config, &route, profile, "one")
            .unwrap();
        let request = profile
            .prepare(
                &[json!({"role":"user","content":"hello"})],
                &ChatOptions::default(),
            )
            .unwrap();
        let auth = &request.headers["authorization"];
        assert!(auth.is_sensitive());
        assert_eq!(
            auth,
            format!("Bearer {}", if paid { KEY } else { ACCESS }).as_str()
        );
        assert_eq!(
            request.url,
            if paid {
                "https://api.x.ai/v1/chat/completions"
            } else {
                "https://api.x.ai/v1/responses"
            }
        );
        assert!(request.headers.contains_key("x-grok-conv-id"));
        assert!(!request.headers.contains_key("chatgpt-account-id"));
        assert!(!request.headers.contains_key("session_id"));
        let binding = Arc::downgrade(&access.identity);
        let grant = profile.grant.as_ref().unwrap();
        assert!(grant.consume(Some(&binding)));
        assert!(!grant.consume(Some(&binding)));
    }
}

#[test]
fn revoked_expired_or_foreign_records_cannot_rebind_a_pending_request_to_a_key() {
    let mut f = mixed("try_both");
    let route = route(XAI, GROK);
    let access = f.access();
    let profile = pending(&f, &access);
    let approved = access
        .authenticate(&f.config, &route, profile.clone(), "one")
        .unwrap();
    let mut settings = f.config.clone();
    settings["cloud"]["xai_credential_policy"] = "api_key_only".into();
    assert!(access
        .authenticate(&settings, &route, profile.clone(), "one")
        .is_err());
    f.config["cloud"]["oauth"][XAI]["expires_at"] = 1.into();
    assert!(access
        .authenticate(&f.config, &route, profile, "one")
        .is_err());
    let expired = f.access();
    let candidate = pending(&f, &expired);
    assert!(candidate.is_xai_subscription());
    assert!(expired
        .authenticate(&f.config, &route, candidate, "one")
        .is_err());
    assert!(expired.subscription_discovery(&f.config, XAI).is_err());
    assert!(ModelAccess::builtin_discovery(&f.config, Some(&f.selector), XAI).is_err());
    access.retire();
    assert!(!approved
        .grant
        .unwrap()
        .consume(Some(&Arc::downgrade(&access.identity))));
    f.config["cloud"]["oauth"][XAI]["refresh_token"] = "".into();
    let authorized = f.access();
    assert!(authorized.catalog(&f.config).unwrap().is_empty());
    assert!(authorized.subscription_discovery(&f.config, XAI).is_err());
    assert!(ModelAccess::builtin_discovery(&f.config, Some(&f.selector), XAI).is_err());
    f.config["cloud"]["xai_credential_policy"] = "subscription_first".into();
    assert!(f.access().catalog(&f.config).unwrap().is_empty());
    f.config["cloud"]["oauth"][XAI]["expires_at"] = (now().unwrap() + 7200).into();
    f.config["cloud"]["oauth"][XAI]["managed_external"] = true.into();
    assert!(f.access().catalog(&f.config).unwrap().is_empty());
}

#[test]
fn provider_override_cannot_redirect_or_replace_an_account_with_synthetic_discovery() {
    for options in [
        json!({"base_url":"https://else.invalid/v1"}),
        json!({"base_url":"http://127.0.0.1:38232"}),
        json!({"base_url":"http://127.0.0.1:38232","synthetic_auth":true}),
        json!({"profile":{"path":"unsafe"}}),
        json!({"enabled":false}),
    ] {
        let mut f = mixed("subscription_first");
        f.config["cloud"]["provider_options"] = json!({(XAI):options});
        for invalid in [false, true] {
            f.config["cloud"]["oauth"][XAI]["managed_external"] = invalid.into();
            let access = f.access();
            assert!(access.catalog(&f.config).unwrap().is_empty());
            assert!(access.subscription_discovery(&f.config, XAI).is_err());
            assert!(ModelAccess::builtin_discovery(&f.config, Some(&f.selector), XAI).is_err());
        }
    }
}

#[cfg(unix)]
#[test]
fn an_unrelated_vault_can_neither_unlock_a_saved_account_nor_enable_a_paid_fallback() {
    let f = mixed("subscription_first");
    let access = f.access();
    let route = route(XAI, GROK);
    let approved = access
        .authenticate(&f.config, &route, pending(&f, &access), "one")
        .unwrap();
    std::fs::write(&f.selector, fernet::Fernet::generate_key()).unwrap();
    assert!(access
        .authenticate(&f.config, &route, pending(&f, &access), "one")
        .is_err());
    assert!(!approved
        .grant
        .unwrap()
        .consume(Some(&Arc::downgrade(&access.identity))));
    assert!(access.subscription_discovery(&f.config, XAI).is_err());
    assert!(ModelAccess::builtin_discovery(&f.config, Some(&f.selector), XAI).is_err());
}

#[test]
fn rate_limit_slots_bind_the_selected_credential_without_changing_transcript_identity() {
    let mut f = mixed("api_key_only");
    let store = CredentialStore::open(&f.selector).unwrap();
    let cloud = &mut f.config["cloud"];
    cloud["pool_strategies"] = json!({(XAI):"round_robin"});
    cloud["credential_pools"] = json!({(XAI):[
        {"id":"one","secret":store.seal("fixture-a").unwrap().encoded()},
        {"id":"two","secret":store.seal("fixture-b").unwrap().encoded()}
    ]});
    cloud["keys"] = json!({});
    let selected = |f: &Fixture, access: &ModelAccess| {
        let profile = access
            .authenticate(&f.config, &route(XAI, GROK), pending(f, access), "one")
            .unwrap();
        (
            profile.cooldown_slot().unwrap(),
            profile.wire_identity(XAI, ""),
        )
    };
    let access = f.access();
    let listing = pending(&f, &access);
    let peek = listing.cooldown_slot().unwrap();
    let (first, wire) = selected(&f, &access);
    assert_eq!(first, peek);
    let peek = listing.cooldown_slot().unwrap();
    let (second, other) = selected(&f, &access);
    assert_eq!(second, peek);
    assert_ne!(first, second);
    assert_eq!(wire, other);
    assert_eq!(first, selected(&f, &access).0);
    f.config["cloud"]["provider_options"]["other"] = json!({"enabled":false});
    assert_eq!(first, selected(&f, &f.access()).0);
    f.config["cloud"]["credential_pools"][XAI][0]["secret"] =
        store.seal("replacement-key").unwrap().encoded().into();
    assert_ne!(first, selected(&f, &f.access()).0);
}

#[test]
fn same_login_survives_refresh_but_account_change_is_a_new_limit_scope() {
    let mut f = mixed("subscription_only");
    let store = CredentialStore::open(&f.selector).unwrap();
    let identity = |f: &Fixture| pending(f, &f.access()).wire_identity(XAI, "");
    let prior = identity(&f);
    f.config["cloud"]["oauth"][XAI]["access_token"] =
        store.seal("refreshed").unwrap().encoded().into();
    assert_eq!(prior, identity(&f));
    f.config["cloud"]["oauth"][XAI]["account_id"] = "other-account".into();
    assert_ne!(prior, identity(&f));
}
