use super::{choose, prepare, Protected, FIRST};
use anyhow::Result;
use serde_json::{json, Value};
use variant1_host::models::{
    foundry::{ID, MODEL},
    ChatProfile, ModelAccess,
};

const DEPLOYMENT: &str = "deployment-v1";
const BASE: &str = "https://a.example.invalid/openai/v1";

fn bound(test: &Protected, base: &str) -> Value {
    let mut settings = test.settings(ID, DEPLOYMENT);
    let cloud = &mut settings["cloud"];
    let secret = cloud["keys"].take();
    cloud["keys"] = json!({});
    cloud["provider_options"][ID] = json!({"base_url":base});
    cloud["credential_pools"][ID] = json!([{"id":"fixture","base_url":base,"secret":secret[ID]}]);
    cloud[MODEL] = DEPLOYMENT.into();
    cloud["model"] = "unrelated".into();
    settings
}

#[tokio::test]
async fn exact_reviewed_deployment_with_one_version_and_no_shared_credentials() -> Result<()> {
    let test = Protected::new();
    for base in ["https://a.example.invalid/openai", BASE] {
        let settings = bound(&test, base);
        let catalog = test.open(&settings);
        let route = catalog.default_route();
        assert_eq!(route["model"], DEPLOYMENT);
        assert!(ChatProfile::builtin(ID, DEPLOYMENT).is_err());
        for name in [ID, "AZURE_AI_FOUNDRY", "azure"] {
            assert!(!ModelAccess::permits_shared_key(&settings["cloud"], name));
        }
        let bare = catalog.profile_for(&route).unwrap();
        assert!(bare.needs_credential());
        assert!(prepare(&bare).is_err());
        let active = catalog.request_profile(&route, "chat").await?;
        let req = prepare(&active)?;
        assert_eq!(req.url, format!("{BASE}/chat/completions"));
        assert_eq!(req.payload["model"], DEPLOYMENT);
        assert!(req.headers["authorization"].is_sensitive());
        assert!(req.headers["authorization"] == format!("Bearer {FIRST}"));
        assert!(!req.payload.to_string().contains(FIRST));
        assert!(catalog.save_default(&choose(ID, "unrelated")).is_err());
        assert!(catalog.save_default(&choose(ID, DEPLOYMENT)).is_ok());
    }
    Ok(())
}

#[tokio::test]
async fn another_key_or_origin_retires_the_grant_before_transport() -> Result<()> {
    let test = Protected::new();
    let settings = bound(&test, BASE);
    let catalog = test.open(&settings);
    let route = catalog.default_route();
    let profile = catalog.request_profile(&route, "chat").await?;
    let pinned = catalog.pin(None, &route)?;
    let token = test.store.seal("fixture-rotated")?;
    catalog.update_cloud(|cfg| {
        cfg["cloud"]["credential_pools"][ID][0]["secret"] = token.encoded().into();
        Ok(())
    })?;
    assert!(catalog.pinned(&pinned, &route, "chat").is_err());
    assert!(prepare(&profile).is_err());
    let mut external = test.profile.get();
    external["cloud"]["provider_options"][ID]["base_url"] = "https://other.example.invalid".into();
    test.profile.put(&external);
    assert!(catalog.request_profile(&route, "chat").await.is_err());
    assert!(test.open(&external).default_route().is_null());
    Ok(())
}

#[test]
fn only_the_canonical_model_explicit_permissions_and_single_authority_count() {
    let test = Protected::new();
    let settings = bound(&test, BASE);
    let reject = |cfg: &Value| {
        let catalog = test.open(cfg);
        assert!(catalog.default_route().is_null());
        assert!(catalog.save_default(&choose(ID, DEPLOYMENT)).is_err());
    };
    let mut missing = settings.clone();
    missing["cloud"]["model"] = DEPLOYMENT.into();
    missing["cloud"].as_object_mut().unwrap().remove(MODEL);
    reject(&missing);
    let mut denied = settings.clone();
    denied["action_surface"]["support_matrix"].as_array_mut().unwrap().push(
        json!({"profile":"trusted-local.v1","model":DEPLOYMENT,"provider":ID,"status":"disabled"})
    );
    reject(&denied);
    for (field, value) in [
        ("profile", json!({"headers":{"other":"fixture"}})),
        ("models", json!([DEPLOYMENT])),
        ("synthetic_auth", json!(true)),
        ("enabled", json!(false)),
        ("base_url", json!(format!("{BASE}/"))),
    ] {
        let mut cfg = settings.clone();
        cfg["cloud"]["provider_options"][ID][field] = value;
        reject(&cfg);
    }
    for marker in ["azure", "Azure-Foundry", "AZURE_AI_FOUNDRY"] {
        let mut cfg = settings.clone();
        cfg["cloud"]["provider_options"][marker] = json!({"base_url":BASE});
        reject(&cfg);
    }
    let mut legacy = settings.clone();
    legacy["cloud"]["keys"][ID] = legacy["cloud"]["credential_pools"][ID][0]["secret"].clone();
    reject(&legacy);
    for enabled in [false, true] {
        let mut cfg = settings.clone();
        let mut old = cfg["cloud"]["credential_pools"][ID][0].clone();
        old["id"] = "old".into();
        old["enabled"] = enabled.into();
        old["base_url"] = "https://other.example.invalid".into();
        cfg["cloud"]["credential_pools"][ID]
            .as_array_mut()
            .unwrap()
            .push(old);
        reject(&cfg);
    }
}
