use super::*;
use crate::{
    credentials::CredentialStore,
    models::{ModelAccess, ModelCatalog},
};
use serde_json::json;
use std::collections::BTreeMap;

const GO: &str = "opencode-go";
const BASE: &str = "https://opencode.ai/inference/go";

fn keyed(id: &str, base: &str) -> codex_tests::Fixture {
    let mut f = codex_tests::Fixture::new();
    let key = CredentialStore::open(&f.selector)
        .unwrap()
        .seal("fixture-user-key")
        .unwrap();
    f.settings = json!({"cloud":{"credential_pools":{(id):[{"id":"reviewed","secret":key.encoded(),"base_url":base}]}}});
    f
}

#[test]
fn go_requires_fresh_destination_review_before_listing_or_chatting() {
    let reported = BTreeMap::from([(
        GO.into(),
        vec![json!({"id":"kimi-k3","context_length":262144})],
    )]);
    let route = json!({"mode":"cloud","provider":GO,"model":"kimi-k3"});
    for old in ["https://opencode.ai/zen/go/v1", ""] {
        let f = keyed(GO, old);
        let access = f.access();
        assert!(ModelAccess::builtin_discovery(&f.settings, Some(&f.selector), GO).is_err());
        let catalog = ModelCatalog::with_discovered(&f.settings, Some(&access), &reported).unwrap();
        assert!(catalog.resolve(&route).is_none());
    }
    let mut f = keyed(GO, BASE);
    let access = f.access();
    assert!(ModelAccess::builtin_discovery(&f.settings, Some(&f.selector), GO).is_ok());
    let catalog = ModelCatalog::with_discovered(&f.settings, Some(&access), &reported)
        .unwrap()
        .direct_routes();
    assert_eq!(catalog.resolve(&route).unwrap().limit, Some(262144));
    assert!(catalog.default.is_null());
    let profile = access
        .authenticate(
            &f.settings,
            &route,
            catalog.profile_for(&route).unwrap(),
            "fixture-chat",
        )
        .unwrap();
    let req = profile
        .prepare(
            &[json!({"role":"user","content":"hi"})],
            &ChatOptions::default(),
        )
        .unwrap();
    assert_eq!(req.url, format!("{BASE}/openai/v1/chat/completions"));
    assert_eq!(req.headers[AUTHORIZATION], "Bearer fixture-user-key");
    assert!(req.headers.contains_key("x-opencode-session"));
    assert!(req
        .validated_url(access.client().unwrap().identity.as_ref())
        .is_ok());
    f.settings["action_surface"] =
        json!({"support_matrix":[{"provider":GO,"profile":"trusted-local.v1","status":"revoked"}]});
    assert!(
        ModelCatalog::with_discovered(&f.settings, Some(&f.access()), &reported)
            .unwrap()
            .resolve(&route)
            .is_none()
    );
}

#[test]
fn regional_minimax_choices_do_not_include_pay_as_you_go_only_variants_or_force_defaults() {
    for (id, base) in [
        ("minimax", "https://api.minimax.io/anthropic"),
        ("minimax-cn", "https://api.minimaxi.com/anthropic"),
    ] {
        let mut f = keyed(id, base);
        let access = f.access();
        let catalog = access.catalog(&f.settings).unwrap().direct_routes();
        assert_eq!(catalog.len(), 3);
        assert!(catalog.default.is_null());
        let route = json!({"mode":"cloud","provider":id,"model":"MiniMax-M4"});
        let profile = access
            .authenticate(
                &f.settings,
                &route,
                catalog.profile_for(&route).unwrap(),
                "demo",
            )
            .unwrap();
        assert_eq!(profile.url(), format!("{base}/v1/messages"));
        assert!(!catalog.providers.to_string().contains("Highspeed"));
        f.settings["cloud"]["provider_options"][id] = json!({"models":["MiniMax-M3"]});
        let constrained = f.access().catalog(&f.settings).unwrap();
        assert_eq!(constrained.len(), 1);
        assert!(constrained.profile_for(&route).is_none());
    }
}
