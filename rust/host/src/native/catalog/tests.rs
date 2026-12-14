mod credentials;
mod desktop;
mod local;

use super::*;
use std::fs;
use tempfile::{tempdir, TempDir};
use variant1_host::sessions::SessionStore;

#[test]
fn requires_explicit_qualification_and_honors_denials() {
    let mut cfg = json!({"mode":"cloud","cloud":{"provider":"custom-local","model":"demo-a","custom_endpoints":[
            {"id":"custom-local","base_url":"http://127.0.0.1:5000/v1","model":"demo-a","models":["demo-b"]},
            {"id":"custom-remote","base_url":"https://example.invalid/v1","model":"demo-a"}]}});
    assert!(ModelCatalog::from_settings(&cfg).unwrap().is_empty());
    cfg["action_surface"] = json!({"support_matrix":[
            {"profile":"trusted-local.v1","model":"demo-*","adapter":"openai.*","status":"developer"},
            {"profile":"trusted-local.v1","model":"demo-b","status":"revoked"}]});
    let selected = ModelCatalog::from_settings(&cfg).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected.default["model"], "demo-a");
    cfg["cloud"]["model"] = json!("demo-b");
    assert_eq!(
        ModelCatalog::from_settings(&cfg).unwrap().default,
        Value::Null
    );
}

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let profile = Self(tempdir().unwrap());
        fs::create_dir(profile.0.path().join("config")).unwrap();
        profile.put(&json!({
            "mode":"cloud", "local":{"model":"unchanged.gguf"},
            "cloud":{
                "provider":"xai","model":"grok-4.6",
                "keys":{"opencode-go":"synthetic-secret"},
                "provider_options":{
                    "xai":{"base_url":"http://127.0.0.1:5123/v1","synthetic_auth":true},
                    "opencode-go":{"base_url":"http://127.0.0.1:5234","synthetic_auth":true,"models":["kimi-k3.1-pro","glm-5.4"]},
                    "openai":{"base_url":"https://not-loopback.invalid/v1","synthetic_auth":true,"models":["gpt-5"]},
                    "anthropic":{"base_url":"http://127.0.0.1:5444","models":["claude-test"]}
                },
                "custom_endpoints":[{
                    "id":"custom-tests","model":"alpha","models":["beta","γ","disabled"],"base_url":"http://127.0.0.1:5345/v1"
                }]
            },
            "action_surface":{"support_matrix":[
                {"profile":"trusted-local.v1","status":"developer"},
                {"profile":"trusted-local.v1","model":"disabled","status":"revoked"}
            ]}
        }));
        profile
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("config/llm_config.json")
    }

    fn put(&self, settings: &Value) {
        fs::write(self.path(), serde_json::to_vec(settings).unwrap()).unwrap();
    }

    fn get(&self) -> Value {
        serde_json::from_slice(&fs::read(self.path()).unwrap()).unwrap()
    }

    fn open(&self) -> Catalog {
        Catalog::open(self.0.path(), None).unwrap()
    }

    fn sessions(&self) -> SessionStore {
        assert!(std::env::var_os("VARIANT1_CONVERSATION_DB").is_none());
        SessionStore::open(self.0.path()).unwrap()
    }
}

fn choose(provider: &str, model: &str) -> Value {
    json!({"type":"mode:set","scope":"default","request_id":"choose","mode":"cloud","provider":provider,"model":model})
}

#[test]
fn saves_exact_choices_without_overwriting_other_settings() {
    let profile = Fixture::new();
    let catalog = profile.open();
    let old = catalog.default_route();
    assert_eq!(old["model"], "grok-4.6");
    let mut staged = profile.get();
    staged["local"]["other"] = json!({"theme":"夜","id":123456789123456789_u64});
    profile.put(&staged);
    let route = catalog
        .save_default(&choose("OpenCode-Go", "kimi-k3.1-pro"))
        .unwrap();
    assert_eq!(
        route,
        json!({"mode":"cloud","provider":"opencode-go","model":"kimi-k3.1-pro"})
    );
    staged["cloud"]["xai_model"] = json!("grok-4.6");
    staged["cloud"]["provider"] = json!("opencode-go");
    staged["cloud"]["opencode-go_model"] = json!("kimi-k3.1-pro");
    assert_eq!(profile.get(), staged);
    let first = catalog.default_route();
    assert_eq!(first["reasoning_effort"], "max");
    assert_eq!(profile.open().default_route(), first);
    assert!(profile.open().profile_for(&old).is_some());
    let mut custom = choose("custom-tests", "γ");
    custom["scope"] = json!("global");
    let next = catalog.save_default(&custom).unwrap();
    assert_eq!(next, catalog.default_route());
    assert_eq!(next["model"], "γ");
    staged["cloud"]["provider"] = json!("custom-tests");
    staged["cloud"]["custom-tests_model"] = json!("γ");
    assert_eq!(profile.get(), staged);
    let restarted = profile.open();
    assert_eq!(restarted.default_route(), next);
    assert!(restarted.profile_for(&first).is_some());
    assert!(restarted.profile_for(&old).is_some());
    custom.as_object_mut().unwrap().remove("scope");
    let mut external = profile.get();
    external["mode"] = json!("local");
    external["cloud"]["provider"] = json!("xai");
    external["cloud"]["xai_model"] = json!("unrelated");
    profile.put(&external);
    assert_eq!(catalog.save_default(&custom).unwrap(), next);
    assert_eq!(profile.open().default_route(), next);
    assert_eq!(profile.get()["cloud"]["xai_model"], "unrelated");
}

#[test]
fn rejects_ambiguous_unqualified_or_malformed_choices_without_touching_files() {
    let profile = Fixture::new();
    let catalog = profile.open();
    let live = catalog.default_route();
    let before = fs::read(profile.path()).unwrap();
    let cases = [
        (json!({"scope":"typo"}), "invalid_scope"),
        (json!({"scope":7}), "invalid_scope"),
        (json!({"session_id":"other"}), "invalid_scope"),
        (json!({"id":"another"}), "invalid_scope"),
        (json!({"reasoning_enabled":false}), "invalid_scope"),
        (json!({"request_id":false}), "invalid_request_id"),
        (json!({"request_id":"x".repeat(513)}), "invalid_request_id"),
        (json!({"mode":"automatic"}), "invalid_mode"),
        (json!({"mode":"local"}), "invalid_local_selection"),
        (json!({"provider":" "}), "invalid_provider"),
        (json!({"provider":false}), "invalid_provider"),
        (json!({"provider":"missing"}), "unknown_provider"),
        (
            json!({"provider":"openai","model":"gpt-5"}),
            "provider_not_configured",
        ),
        (
            json!({"provider":"anthropic","model":"claude-test"}),
            "provider_not_configured",
        ),
        (json!({"model":null}), "invalid_model"),
        (json!({"model":["gamma"]}), "invalid_model"),
        (json!({"model":" "}), "invalid_model"),
        (json!({"model":"alpha\n"}), "invalid_model"),
        (json!({"model":"x".repeat(301)}), "invalid_model"),
        (json!({"model":"ALPHA"}), "unsupported_model_route"),
        (json!({"model":"disabled"}), "unsupported_model_route"),
        (
            json!({"model":"synthetic-secret"}),
            "unsupported_model_route",
        ),
        (json!({"model":"kimi-k3.1-pro"}), "unsupported_model_route"),
    ];
    for (patch, code) in cases {
        let mut cmd = choose("custom-tests", "alpha");
        cmd.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (actual, message) = catalog.save_default(&cmd).unwrap_err();
        assert_eq!(actual, code);
        assert!(!message.is_empty() && !message.contains("synthetic-secret"));
    }
    for field in ["mode", "provider", "model"] {
        let mut cmd = choose("custom-tests", "alpha");
        cmd.as_object_mut().unwrap().remove(field);
        assert!(catalog.save_default(&cmd).is_err());
    }
    assert!(catalog
        .save_default(&json!({"mode":"local","provider":"local"}))
        .is_err());
    assert_eq!(catalog.default_route(), live);
    assert_eq!(fs::read(profile.path()).unwrap(), before);
    assert_eq!(
        fs::read_dir(profile.path().parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn lock_conflicts_and_reconfigured_routes_fail_without_publishing_a_new_default() {
    let profile = Fixture::new();
    let catalog = profile.open();
    let first = catalog.default_route();
    let cmd = choose("opencode-go", "glm-5.4");
    let original = profile.get();
    let lock = fs::File::create(catalog.dir.join("llm_config.json.lock")).unwrap();
    lock.try_lock().unwrap();
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    assert_eq!(profile.get(), original);
    assert_eq!(catalog.default_route(), first);
    drop(lock);
    for changed in [
        json!({"base_url":"http://127.0.0.1:9999"}),
        json!({"base_url":"https://not-loopback.invalid"}),
        json!({"enabled":false}),
        json!({"synthetic_auth":false}),
        json!({"models":["kimi-k3.1-pro"]}),
    ] {
        let mut staged = original.clone();
        staged["cloud"]["provider_options"]["opencode-go"]
            .as_object_mut()
            .unwrap()
            .extend(changed.as_object().unwrap().clone());
        profile.put(&staged);
        assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
        assert_eq!(profile.get(), staged);
        assert_eq!(catalog.default_route(), first);
    }
    profile.put(&original);
    let mut edit = original.clone();
    edit["unrelated"] = true.into();
    assert!(document::update(&catalog.dir, |staged| {
        staged["mode"] = "local".into();
        profile.put(&edit);
        Ok(())
    })
    .is_err());
    assert_eq!(profile.get(), edit);
    assert_eq!(catalog.default_route(), first);
    assert_eq!(fs::read_dir(&catalog.dir).unwrap().count(), 2);
    catalog.save_default(&cmd).unwrap();
    assert_eq!(profile.get()["unrelated"], true);
    assert_eq!(catalog.default_route(), profile.open().default_route());
}

#[test]
fn new_chats_pin_once_with_creation_and_restarts_never_reassign_existing_chats() {
    let profile = Fixture::new();
    let catalog = profile.open();
    let original = catalog.default_route();
    let store = profile.sessions();
    let first = store.active_with_default(&original).unwrap();
    let legacy = store.create("", "waiting").unwrap();
    assert_eq!(
        store.model_route(&first.session_id).unwrap(),
        Some(original.clone())
    );
    catalog
        .save_default(&choose("opencode-go", "kimi-k3.1-pro"))
        .unwrap();
    let selected = catalog.default_route();
    assert_eq!(store.active_with_default(&selected).unwrap(), legacy);
    assert_eq!(
        store.create_with_default("", "waiting", &selected).unwrap(),
        legacy
    );
    assert_eq!(store.model_route(&legacy.session_id).unwrap(), None);
    let new = store.create_with_default("", "second", &selected).unwrap();
    assert_eq!(store.model_route(&new.session_id).unwrap(), Some(selected));
    assert_eq!(
        store.model_route(&first.session_id).unwrap(),
        Some(original.clone())
    );
    let pinned = json!({"mode":"cloud","provider":"custom-tests","model":"beta"});
    store.set_model_route(&new.session_id, &pinned).unwrap();
    assert_eq!(
        store.create_with_default("", "second", &original).unwrap(),
        new
    );
    assert_eq!(
        store.model_route(&new.session_id).unwrap(),
        Some(pinned.clone())
    );
    drop(store);
    let next = catalog
        .save_default(&choose("custom-tests", "alpha"))
        .unwrap();
    let reopened = profile.sessions();
    reopened.active_with_default(&next).unwrap();
    assert_eq!(reopened.model_route(&legacy.session_id).unwrap(), None);
    assert_eq!(
        reopened.model_route(&first.session_id).unwrap(),
        Some(original)
    );
    assert_eq!(reopened.model_route(&new.session_id).unwrap(), Some(pinned));
    let third = reopened
        .create_with_default("", "third", &profile.open().default_route())
        .unwrap();
    assert_eq!(reopened.model_route(&third.session_id).unwrap(), Some(next));
}

#[test]
fn route_write_failure_rolls_back_the_chat_and_request_receipt() {
    let profile = Fixture::new();
    let store = profile.sessions();
    let bad = json!({"mode":"invalid"});
    let route = profile.open().default_route();
    assert!(store.active_with_default(&bad).is_err());
    assert!(store.list().unwrap().is_empty());
    let first = store.active_with_default(&route).unwrap();
    assert!(store.create_with_default("", "second", &bad).is_err());
    assert_eq!(store.active().unwrap(), first);
    assert_eq!(store.list().unwrap().len(), 1);
    let second = store.create_with_default("", "second", &route).unwrap();
    assert_eq!(store.model_route(&second.session_id).unwrap(), Some(route));
}

#[test]
fn parallel_saves_keep_live_and_restart_defaults_in_sync() {
    let profile = Fixture::new();
    let catalog = profile.open();
    std::thread::scope(|tasks| {
        for model in [
            "alpha", "beta", "γ", "alpha", "β-test", "beta", "γ", "alpha",
        ] {
            let catalog = &catalog;
            tasks.spawn(move || {
                let saved = catalog.save_default(&choose("custom-tests", model));
                if model == "β-test" {
                    assert_eq!(saved.unwrap_err().0, "unsupported_model_route");
                } else {
                    assert_eq!(saved.unwrap()["model"], model);
                }
            });
        }
    });
    assert_eq!(catalog.default_route(), profile.open().default_route());
    assert_eq!(
        catalog.default_route()["model"],
        profile.get()["cloud"]["custom-tests_model"]
    );
}

#[test]
fn missing_or_damaged_model_configuration_is_never_replaced() {
    let empty = tempdir().unwrap();
    let catalog = Catalog::open(empty.path(), None).unwrap();
    assert!(catalog.default_route().is_null());
    let cmd = choose("custom-tests", "alpha");
    assert!(catalog.save_default(&cmd).is_err());
    assert!(!empty.path().join("config").exists());
    let profile = Fixture::new();
    let catalog = profile.open();
    let old = catalog.default_route();
    for invalid in [
        b"{".as_slice(),
        b"null",
        br#"{"cloud":false}"#,
        br#"{"cloud":{},"secret":{"$serde_json::private::Number":"23"}}"#,
    ] {
        fs::write(profile.path(), invalid).unwrap();
        assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
        assert_eq!(catalog.default_route(), old);
        assert_eq!(fs::read(profile.path()).unwrap(), invalid);
    }
    fs::remove_file(profile.path()).unwrap();
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    assert!(!profile.path().exists());
}

#[cfg(unix)]
#[test]
fn rejects_linked_configuration_lock_and_parent_paths() {
    use std::os::unix::fs::symlink;
    let profile = Fixture::new();
    let other = Fixture::new();
    let original = other.get();
    let catalog = profile.open();
    let cmd = choose("custom-tests", "alpha");
    let lock = catalog.dir.join("llm_config.json.lock");
    symlink(other.path(), &lock).unwrap();
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    fs::remove_file(&lock).unwrap();
    fs::remove_file(profile.path()).unwrap();
    symlink(other.path(), profile.path()).unwrap();
    assert!(Catalog::open(profile.0.path(), None).is_err());
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    fs::remove_file(profile.path()).unwrap();
    fs::hard_link(other.path(), profile.path()).unwrap();
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    fs::remove_file(profile.path()).unwrap();
    fs::remove_file(&lock).unwrap();
    fs::remove_dir(&catalog.dir).unwrap();
    symlink(other.path().parent().unwrap(), &catalog.dir).unwrap();
    assert!(Catalog::open(profile.0.path(), None).is_err());
    assert_eq!(catalog.save_default(&cmd).unwrap_err(), SAVE_FAILED);
    assert_eq!(other.get(), original);
    assert_eq!(catalog.default_route()["model"], "grok-4.6");
}

#[test]
#[ignore = "requires the backend Python interpreter"]
fn interoperates_with_python_save_and_lock_protocols() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let profile = Fixture::new();
    let catalog = profile.open();
    let choice = choose("custom-tests", "γ");
    let saved = catalog.save_default(&choice).unwrap();
    let mut child = Command::new(python);
    child
        .env_clear()
        .current_dir(profile.0.path())
        .env("HOME", profile.0.path())
        .env("USERPROFILE", profile.0.path());
    for key in ["SYSTEMROOT", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let mut child = child
        .args([
            "-I",
            "-B",
            "-X",
            "utf8",
            "-c",
            r#"
import sys
from copy import deepcopy
sys.path.insert(0, sys.argv[1])
from file_lock import locked_file
from llm_router_config import load_llm_config, save_config
path = 'config/llm_config.json'
doc = load_llm_config(path, preserve_invalid=False)
assert doc['mode'] == 'cloud'
cloud = doc['cloud']
assert cloud['provider'] == 'custom-tests'
assert cloud['custom-tests_model'] == 'γ'
assert cloud['xai_model'] == 'grok-4.6'
baseline = deepcopy(doc)
patch = {'provider': 'opencode-go', 'opencode-go_model': 'kimi-k3.1-pro'}
cloud.update(patch)
assert save_config(path, doc, strict=True, baseline=baseline, explicit={'cloud': patch})
with locked_file(path + '.lock'):
    print('locked', flush=True)
    sys.stdin.read()
"#,
        ])
        .arg(&backend)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let held = catalog.save_default(&choice);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(line.trim(), "locked");
    assert_eq!(held.unwrap_err(), SAVE_FAILED);
    assert_eq!(catalog.default_route(), saved);
    let restarted = profile.open();
    let next = restarted.default_route();
    assert_eq!(next["model"], "kimi-k3.1-pro");
    assert_eq!(next["reasoning_effort"], "max");
    restarted.save_default(&choice).unwrap();
    assert_eq!(profile.open().default_route(), saved);
    assert_eq!(profile.get()["cloud"]["opencode-go_model"], "kimi-k3.1-pro");
}
