use super::{google, rules, workspace, ChatProfile, Controls, ModelCatalog};
use crate::credentials::subscription::{google::PROVIDER, WORKSPACE};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const LEGACY: &str = "google-antigravity";
const MODEL: &str = "gemini-3-flash-preview";
const OTHER: &str = "gemini-fixture";

fn settings() -> Value {
    json!({"mode":"cloud","cloud":{
        "provider":PROVIDER, "model":MODEL,
        "oauth":{
            (PROVIDER):{"workspace_models":[{"id":MODEL},{"id":OTHER}]},
            (LEGACY):{"workspace_models":[{"id":"gemini-unrelated"}]}
        },
        "keys":{"gemini":"unused"},
        "provider_options":{"gemini":{"enabled":false}}
    }})
}

#[test]
fn explicit_denials_cover_both_subscription_names_and_both_adapter_coordinates() {
    let profile = ChatProfile::subscription(PROVIDER, MODEL).unwrap();
    let adapter = profile.adapter();
    assert_eq!(adapter, "google_ai.generate_content");
    assert!(google::supported(&[], MODEL, adapter));
    assert!(!google::supported(&[], MODEL, "gemini.generate_content"));
    assert!(!google::supported(&[], "other-model", adapter));
    for provider in [PROVIDER, LEGACY] {
        for wire in [adapter, "gemini.generate_content", "gemini.*", "*"] {
            let config = json!({"action_surface":{"support_matrix":[
                {"profile":"trusted-local.v1","provider":PROVIDER,"model":"gemini-*","adapter":adapter,"status":"qualified"},
                {"profile":"trusted-local.v1","provider":provider,"model":MODEL,"adapter":wire,"status":"revoked"},
                {"profile":"trusted-local.v1","provider":"gemini","model":"*","adapter":"*","status":"revoked"}
            ]}});
            let rules = rules(&config).unwrap();
            assert!(!google::supported(&rules, MODEL, adapter));
            assert!(google::supported(&rules, OTHER, adapter));
        }
    }
}

#[test]
fn checked_rows_narrow_the_current_account_and_cannot_supply_settings_or_aliases() {
    let mut cfg = settings();
    let cloud = &mut cfg["cloud"];
    let first = json!({"id":MODEL});
    let second = json!({"id":OTHER});
    let mut live = BTreeMap::from([
        ("gemini".into(), vec![first.clone()]),
        (LEGACY.into(), vec![first.clone()]),
    ]);
    assert_eq!(
        workspace::selected(cloud, PROVIDER, &live),
        Some((vec![&first, &second], false))
    );
    live.insert(
        PROVIDER.into(),
        vec![
            json!({"id":MODEL,"reasoning":{"supported":false}}),
            second.clone(),
            json!({"id":"gemini-unrelated"}),
        ],
    );
    assert_eq!(
        workspace::selected(cloud, PROVIDER, &live),
        Some((vec![&second], true))
    );
    live.insert(PROVIDER.into(), vec![]);
    assert_eq!(
        workspace::selected(cloud, PROVIDER, &live),
        Some((vec![], true))
    );
    cloud["provider_options"][PROVIDER]["discover_models"] = false.into();
    assert_eq!(
        workspace::selected(cloud, PROVIDER, &live),
        Some((vec![&first, &second], false))
    );
    cloud["oauth"][PROVIDER]["listing_unavailable"] = true.into();
    assert!(workspace::selected(cloud, PROVIDER, &live).is_none());
    cloud["oauth"][PROVIDER] = Value::Null;
    assert!(workspace::selected(cloud, PROVIDER, &live).is_none());
}

#[test]
fn lists_are_intersections_and_cannot_reenable_explicitly_disabled_models() {
    let mut config = settings();
    let cloud = &mut config["cloud"];
    let live = BTreeMap::new();
    for id in [PROVIDER, LEGACY] {
        for denied in [
            json!({"enabled":false}),
            json!({"models":[]}),
            json!({"models":MODEL}),
            json!({"models":["gemini-*"]}),
            json!({"models":[MODEL,{"id":MODEL,"enabled":false}]}),
            json!({"models":[{"id":MODEL,"disabled":true}]}),
        ] {
            cloud["provider_options"][id] = denied;
            assert!(workspace::selected(cloud, PROVIDER, &live)
                .unwrap()
                .0
                .is_empty());
        }
        cloud["provider_options"][id] = json!({});
    }
    cloud["provider_options"][PROVIDER] = json!({"models":[MODEL,OTHER,"gemini-unrelated"]});
    cloud["provider_options"][LEGACY] = json!({"models":[{"id":MODEL},"gemini-unrelated"]});
    assert_eq!(
        workspace::selected(cloud, PROVIDER, &live).unwrap().0,
        vec![&json!({"id":MODEL})]
    );
}

#[test]
fn no_unattended_default_or_seed_grants_and_no_foreign_reasoning_override() {
    let mut config = settings();
    config["cloud"]["provider_options"][PROVIDER] = json!({
        "synthetic_auth":true,"base_url":"http://127.0.0.1:1","models":[MODEL]
    });
    let live = BTreeMap::from([(PROVIDER.into(), vec![json!({"id":MODEL})])]);
    let catalog = ModelCatalog::with_discovered(&config, None, &live).unwrap();
    let route = json!({"mode":"cloud","provider":PROVIDER,"model":MODEL});
    assert!(catalog.default.is_null());
    assert!(catalog.normalized_route(&route).is_none());
    assert!(catalog.profile_for(&route).is_none());
    assert_eq!(workspace::destination(PROVIDER), Some(google::BASE));
    assert!(workspace::destination(WORKSPACE).is_some());
    assert!(workspace::destination("gemini").is_none());
    assert!(workspace::destination(LEGACY).is_none());
    let profile = ChatProfile::subscription(PROVIDER, MODEL).unwrap();
    let controls = Controls::new(
        &profile,
        &json!({"reasoning":{"supported":false,"effort":["max"]}}),
    );
    let mut row = json!({});
    controls.write(&mut row);
    assert_eq!(
        row["reasoning_efforts"],
        json!(["minimal", "low", "medium", "high"])
    );
    assert_eq!(row["default_reasoning_effort"], "high");
    assert!(controls
        .select(&json!({"reasoning_effort":"max"}), false)
        .is_none());
}
