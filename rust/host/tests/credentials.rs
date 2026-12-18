use serde_json::{json, Value};
#[cfg(unix)]
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use tempfile::tempdir;
use variant1_host::credentials::{
    service_key, CredentialError, CredentialPools, CredentialSource, CredentialStore, Lease,
    PoolSummary, Strategy,
};

const BASE: &str = "http://127.0.0.1:4343/v1";
const OTHER: &str = "http://127.0.0.1:4344/v1";
const MARKER: &str = "synthetic-credential-marker-Ω";
const NAME: &str = "synthetic";

fn create(root: &Path) -> CredentialStore {
    let key = root.join("test.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&key)
            .unwrap();
        writeln!(f, "{}", fernet::Fernet::generate_key()).unwrap();
    }
    CredentialStore::open(&key).unwrap()
}

fn lease(pools: &CredentialPools, now: u64) -> Lease {
    pools.resolve_model(NAME, BASE, now).unwrap().unwrap()
}

fn valid(lease: &Lease, expected: &str) -> bool {
    lease
        .with_secret_for(&format!("{BASE}/chat/completions"), |text| text == expected)
        .unwrap()
}

#[test]
fn provider_values_cannot_serve_as_profile_permissions() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let binding = "a".repeat(64);
    let text = format!("variant1.profile-access.v1:{binding}:both");
    let token = store.seal(&text).unwrap();
    assert!(store
        .open_profile_access(token.encoded(), &binding)
        .is_err());
    assert!(store.seal(&format!("\0{text}")).is_err());
    for (models, services) in [(true, false), (false, true), (true, true)] {
        let choice = store
            .seal_profile_access(&binding, models, services)
            .unwrap();
        assert_eq!(
            store
                .open_profile_access(choice.encoded(), &binding)
                .unwrap(),
            (models, services)
        );
        assert!(store.open_profile_access(choice.encoded(), "b").is_err());
    }
    assert!(store.seal_profile_access(&binding, false, false).is_err());
}

#[cfg(unix)]
#[test]
fn reopened_stores_share_the_selected_key_until_the_last_user_releases_it() {
    let root = tempdir().unwrap();
    let initial = create(root.path());
    let path = root.path().join("test.key");
    let selected = CredentialStore::select(&path).unwrap();
    let other = CredentialStore::open(&path).unwrap();
    fs::write(&path, fernet::Fernet::generate_key()).unwrap();
    assert!(initial.seal(MARKER).is_err());
    assert!(selected.seal(MARKER).is_err());
    assert!(CredentialStore::open(&path).is_err());
    drop(selected);
    assert!(CredentialStore::open(&path).is_err());
    drop(other);
    assert!(CredentialStore::open(&path).unwrap().seal(MARKER).is_ok());
}

#[test]
fn public_metadata_and_errors_do_not_include_secrets_tokens_paths_or_labels() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let sealed = store.seal(MARKER).unwrap();
    let input = json!({"cloud":{"credential_pools":{(NAME):[{
        "id":"example-id","label":MARKER,"secret":sealed.encoded(),"last_error":MARKER
    }]},"credential_revisions":{(NAME):7}}});
    let original = input.clone();
    let mut output = format!("{store:?} {sealed:?}");
    let pools = CredentialPools::from_settings(&input, store).unwrap();
    let summary = pools.summary(NAME, 100).unwrap();
    assert_eq!(
        summary,
        PoolSummary {
            stored: 1,
            enabled: 1,
            eligible: 1,
            strategy: Strategy::Priority,
            revision: 7
        }
    );
    let selected = lease(&pools, 100);
    assert_eq!(selected.source(), CredentialSource::Pool);
    assert!(valid(&selected, MARKER));
    assert_eq!(selected.provider(), NAME);
    assert_eq!(selected.credential_id(), "example-id");
    let error = selected
        .with_secret_for(&format!("{OTHER}/{MARKER}"), |_| {
            panic!("wrong destination")
        })
        .unwrap_err();
    output.push_str(&format!(
        "{pools:?} {summary:?} {selected:?} {error} {error:?}"
    ));
    for hidden in [
        MARKER,
        sealed.encoded(),
        "example-id",
        BASE,
        root.path().to_str().unwrap(),
    ] {
        assert!(!output.contains(hidden));
    }
    assert_eq!(original, input);
}

#[test]
fn priority_id_and_frozen_cursors_are_applied_after_eligibility_checks() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let sealed = store.seal(MARKER).unwrap();
    let settings = json!({"cloud":{
        "pool_strategies":{(NAME):"round_robin"},"pool_cursors":{(NAME):1},
        "credential_pools":{(NAME):[
            {"id":"disabled","secret":"malformed","enabled":false,"priority":-1000},
            {"id":"expired","secret":"malformed","expires_at":300,"priority":-11},
            {"id":"late","secret":sealed.encoded(),"cooldown_until":300.2,"priority":-10},
            {"id":"b","secret":sealed.encoded(),"priority":0},
            {"id":"a","secret":sealed.encoded(),"priority":0},
            {"id":"early","secret":sealed.encoded(),"priority":-5}
        ]}
    }});
    let pools = CredentialPools::from_settings(&settings, store).unwrap();
    assert_eq!(pools.summary(NAME, 300).unwrap().eligible, 3);
    assert_eq!(pools.summary(NAME, 301).unwrap().eligible, 4);
    for (at, id) in [
        (300, "a"),
        (300, "b"),
        (300, "early"),
        (301, "early"),
        (301, "a"),
        (301, "b"),
        (301, "late"),
    ] {
        assert_eq!(lease(&pools, at).credential_id(), id);
    }
    assert_eq!(settings["cloud"]["pool_cursors"][NAME], 1);
}

#[test]
fn legacy_record_is_deduplicated_and_service_boundaries_are_explicit() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let secret = store.seal(MARKER).unwrap();
    let dedicated = store.seal("service-specific").unwrap();
    let key = service_key(" Web_Search ", "ACME_CLOUD").unwrap();
    assert_eq!(key, "service-web-search-acme-cloud");
    let input = json!({"cloud":{
        "keys":{(NAME):secret.encoded(),(key.clone()):secret.encoded()},
        "credential_pools":{
            (key.clone()):[{"id":"legacy-primary","secret":dedicated.encoded()}],
            (NAME):[{"id":"other","secret":dedicated.encoded(),"priority":5}]
        }
    }});
    let pools = CredentialPools::from_settings(&input, store).unwrap();
    let first = lease(&pools, 0);
    assert_eq!(first.source(), CredentialSource::Legacy);
    assert_eq!(first.credential_id(), "legacy-primary");
    assert!(valid(&first, MARKER));
    let service = pools
        .resolve_service("web_search", "acme-cloud", BASE, Some(NAME), 0)
        .unwrap()
        .unwrap();
    assert!(valid(&service, "service-specific"));
    assert_eq!(service.source(), CredentialSource::Service);
    assert_eq!(pools.summary(&key, 0).unwrap().stored, 1);
    assert!(pools.resolve_model(&key, BASE, 0).is_err());
    assert!(pools
        .resolve_service("web", "acme", BASE, None, 0)
        .unwrap()
        .is_none());
    let shared = pools
        .resolve_service("web", "acme", BASE, Some(NAME), 0)
        .unwrap()
        .unwrap();
    assert_eq!(shared.source(), CredentialSource::Inference);
    assert!(valid(&shared, MARKER));
    assert!(pools
        .resolve_service("web", "acme", OTHER, Some(NAME), 0)
        .is_err());
}

#[test]
fn credentials_stay_bound_to_the_approved_endpoint_and_base_path() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let secret = store.seal(MARKER).unwrap();
    let input = json!({"cloud":{"keys":{(NAME):secret.encoded()}}});
    let pools = CredentialPools::from_settings(&input, store).unwrap();
    assert_eq!(
        pools
            .resolve_service("web", "dedicated", BASE, Some(NAME), 1)
            .unwrap_err(),
        CredentialError::InvalidDestination
    );
    let item = lease(&pools, 0);
    assert_eq!(item.base_url(), BASE);
    assert!(item
        .with_secret_for(&format!("{BASE}/models/demo?alt=sse"), |v| v == MARKER)
        .unwrap());
    assert!(valid(
        &pools
            .resolve_model(NAME, &format!("{BASE}/"), 1)
            .unwrap()
            .unwrap(),
        MARKER
    ));
    for target in [
        OTHER,
        "https://127.0.0.1:4343/v1",
        "http://127.0.0.1:4343/v10",
        "http://127.0.0.1:4343/v1/../elsewhere",
        "http://127.0.0.1:4343/v1/%2felsewhere",
        "http://127.0.0.1:4343/v1/#fragment",
        "http://other@127.0.0.1:4343/v1",
        "http://fixture.invalid/v1",
        "https://fixture.invalid/v1",
        "https://127.0.0.1.invalid/v1",
        "file:///fixture",
    ] {
        assert!(item
            .with_secret_for(target, |_| panic!("wrong destination"))
            .is_err());
        assert!(pools.resolve_model(NAME, target, 1).is_err());
    }
    let root_later = tempdir().unwrap();
    let store = create(root_later.path());
    let sealed = store.seal(MARKER).unwrap();
    let input = json!({"cloud":{
        "keys":{"model":sealed.encoded()},"provider_options":{"model":{"base_url":BASE}},
        "credential_pools":{(NAME):[{"id":"dedicated","base_url":OTHER,"secret":sealed.encoded()}]}
    }});
    let pools = CredentialPools::from_settings(&input, store).unwrap();
    assert!(pools.resolve_model(NAME, BASE, 1).is_err());
    assert!(pools.resolve_model("model", OTHER, 1).is_err());
    assert!(pools
        .resolve_service("web", "acme", BASE, Some("model"), 1)
        .unwrap()
        .is_some());
}

#[test]
fn failed_token_cannot_leak_or_trigger_implicit_account_fallback() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let sealed = store.seal(MARKER).unwrap();
    let mut changed = sealed.encoded().to_owned();
    changed.replace_range(41..42, if &changed[41..42] == "A" { "B" } else { "A" });
    for invalid in [
        "unsupported:rejected",
        "plain:c3ludGhldGlj",
        "unprefixed",
        MARKER,
        &changed,
    ] {
        let input = json!({"cloud":{
            "keys":{(NAME):sealed.encoded()},
            "provider_options":{(NAME):{"base_url":BASE}},
            "credential_pools":{"service-web-demo":[
                {"id":"a","secret":invalid},
                {"id":"b","secret":sealed.encoded()}
            ]},
            "pool_strategies":{"service-web-demo":"round_robin"}
        }});
        let pools = CredentialPools::from_settings(
            &input,
            CredentialStore::open(&root.path().join("test.key")).unwrap(),
        )
        .unwrap();
        for _ in 0..2 {
            let err = pools
                .resolve_service("web", "demo", BASE, Some(NAME), 1)
                .unwrap_err();
            assert_eq!(err, CredentialError::InvalidToken);
            assert!(!format!("{err:?} {err}").contains(invalid));
        }
    }
}

#[test]
fn retry_outcomes_observe_cooldowns_and_reject_stale_updates() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let secret = store.seal(MARKER).unwrap();
    let input = json!({"cloud":{"keys":{(NAME):secret.encoded()}}});
    let pools = CredentialPools::from_settings(&input, store).unwrap();
    let mut now = 200;
    for (status, retry, expected) in [
        (400, None, 0),
        (404, None, 0),
        (413, None, 0),
        (415, None, 0),
        (422, None, 0),
        (401, None, 3600),
        (403, None, 3600),
        (402, None, 21600),
        (500, None, 30),
        (429, None, 60),
        (429, Some(0), 1),
        (429, Some(200000), 86400),
        (429, Some(19), 19),
    ] {
        let selected = lease(&pools, now);
        pools.mark_success(&selected).unwrap();
        pools.mark_failure(&selected, status, retry, now).unwrap();
        if expected > 0 {
            assert_eq!(
                selected
                    .with_secret_for(BASE, |_| panic!("revoked"))
                    .unwrap_err(),
                CredentialError::StaleLease
            );
            assert_eq!(
                pools.mark_success(&selected).unwrap_err(),
                CredentialError::StaleLease
            );
            assert!(pools
                .resolve_model(NAME, BASE, now + expected - 1)
                .unwrap()
                .is_none());
        }
        now += expected;
        assert!(pools.resolve_model(NAME, BASE, now).unwrap().is_some());
    }
    let replacement = CredentialPools::from_settings(
        &input,
        CredentialStore::open(&root.path().join("test.key")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        replacement.mark_success(&lease(&pools, now)).unwrap_err(),
        CredentialError::StaleLease
    );
    let old = lease(&pools, now);
    drop(pools);
    assert_eq!(
        old.with_secret_for(BASE, |_| panic!("retired"))
            .unwrap_err(),
        CredentialError::StaleLease
    );
}

#[test]
fn concurrent_rotation_is_serialized_without_configuration_writes() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let secret = store.seal(MARKER).unwrap();
    let cfg = json!({"cloud":{"credential_pools":{(NAME):[
        {"id":"a","secret":secret.encoded()},{"id":"b","secret":secret.encoded()}
    ]},"pool_strategies":{(NAME):"round_robin"}}});
    let pools = Arc::new(CredentialPools::from_settings(&cfg, store).unwrap());
    let barrier = Arc::new(Barrier::new(10));
    let threads: Vec<_> = (0..10)
        .map(|_| {
            let pools = pools.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                (0..8)
                    .filter(|_| lease(&pools, 1).credential_id() == "a")
                    .count()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .sum::<usize>(),
        40
    );
    assert!(cfg["cloud"].get("pool_cursors").is_none());
}

#[test]
fn ambiguous_or_invalid_settings_fail_before_access() {
    let root = tempdir().unwrap();
    let store = create(root.path());
    let token = store.seal(MARKER).unwrap();
    for rows in [
        json!([{"id":"same","secret":token.encoded()},{"id":"same","secret":token.encoded()}]),
        json!([{"id":"test","secret":token.encoded(),"enabled":"yes"}]),
        json!([{"id":"test","secret":token.encoded(),"cooldown_until":"invalid"}]),
        json!([{"secret":token.encoded()}]),
        json!(["not-a-record"]),
    ] {
        let source = json!({"cloud":{"credential_pools":{(NAME):rows}}});
        let fresh = CredentialStore::open(&root.path().join("test.key")).unwrap();
        assert_eq!(
            CredentialPools::from_settings(&source, fresh).unwrap_err(),
            CredentialError::InvalidSettings
        );
    }
    let source = json!({"cloud":{"credential_pools":{(NAME):[
        {"id":"test","secret":token.encoded(),"base_url":"https://test.invalid?key=test"}
    ]}}});
    let fresh = CredentialStore::open(&root.path().join("test.key")).unwrap();
    assert_eq!(
        CredentialPools::from_settings(&source, fresh).unwrap_err(),
        CredentialError::InvalidDestination
    );
    for text in ["", "  ", "\n", "before\r\nafter", "\0"] {
        assert!(store.seal(text).is_err());
    }
}

#[cfg(unix)]
#[test]
fn unix_key_ownership_modes_and_file_type_are_rechecked_without_creation() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempdir().unwrap();
    let private = root.path().join("private");
    fs::create_dir(&private).unwrap();
    let key = private.join("test.key");
    assert!(CredentialStore::open(&key).is_err());
    assert!(!key.exists());
    let store = create(&private);
    let sealed = store.seal(MARKER).unwrap();
    let pools =
        CredentialPools::from_settings(&json!({"cloud":{"keys":{(NAME):sealed.encoded()}}}), store)
            .unwrap();
    assert!(valid(&lease(&pools, 0), MARKER));
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        pools.resolve_model(NAME, BASE, 1).unwrap_err(),
        CredentialError::Unavailable
    );
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(pools.resolve_model(NAME, BASE, 2).is_err());
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    let real = root.path().join("other.key");
    fs::rename(&key, &real).unwrap();
    symlink(&real, &key).unwrap();
    assert!(pools.resolve_model(NAME, BASE, 3).is_err());
    fs::remove_file(&key).unwrap();
    fs::hard_link(&real, &key).unwrap();
    assert!(pools.resolve_model(NAME, BASE, 4).is_err());
    fs::remove_file(&key).unwrap();
    assert!(CredentialStore::open(&private).is_err());
    assert!(pools.resolve_model(NAME, BASE, 4).is_err());
    assert!(!key.exists());
    let replacement = create(&private);
    assert!(replacement.seal(MARKER).is_ok());
    assert_eq!(
        pools.resolve_model(NAME, BASE, 5).unwrap_err(),
        CredentialError::Unavailable
    );
    let reopened = CredentialPools::from_settings(
        &json!({"cloud":{"keys":{(NAME):sealed.encoded()}}}),
        replacement,
    )
    .unwrap();
    assert_eq!(
        reopened.resolve_model(NAME, BASE, 6).unwrap_err(),
        CredentialError::InvalidToken
    );
    fs::rename(&real, &key).unwrap();
    assert!(valid(&lease(&pools, 7), MARKER));
    assert_eq!(
        reopened.resolve_model(NAME, BASE, 8).unwrap_err(),
        CredentialError::Unavailable
    );
}

fn python(root: &Path, script: &str, input: &str) -> Vec<u8> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../backend")
        .canonicalize()
        .unwrap();
    let interpreter = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let mut child = Command::new(interpreter)
        .current_dir(root)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| {
            name.eq_ignore_ascii_case(std::ffi::OsStr::new("SystemRoot"))
                || name.eq_ignore_ascii_case(std::ffi::OsStr::new("WINDIR"))
        }))
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("VARIANT1_SECRETSTORE_KEY", root.join("test.key"))
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(script)
        .arg(backend)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "isolated Python interop failed");
    assert!(out.stderr.is_empty());
    out.stdout
}

#[test]
#[ignore = "requires the development Python virtual environment"]
fn python_pool_and_secretstore_interoperate_both_directions() {
    let root = tempdir().unwrap();
    let encoded = python(
        root.path(),
        r#"
import json, sys
sys.path.insert(0,sys.argv[1])
from security import secretstore
from model_providers.credentials import CredentialPoolStore
from service_credentials import credential_key
settings={}
pool=CredentialPoolStore(settings,lambda name:name,lambda:True)
pool.add("synthetic","fixture-value-A",priority=5)
pool.add("synthetic","fixture-value-B",priority=3)
pool.replace(credential_key("Web","Acme_Cloud"),"synthetic-credential-marker-Ω")
settings["cloud"]["keys"]={"synthetic":secretstore.encrypt("legacy-value")}
pool.set_strategy("synthetic","round_robin")
settings["expected"]=[pool.leases("synthetic")[0].credential_id for _ in range(6)]
print(json.dumps(settings))
"#,
        "",
    );
    assert!(!String::from_utf8_lossy(&encoded).contains("fixture-value"));
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    let store = CredentialStore::open(&root.path().join("test.key")).unwrap();
    let encrypted = store.seal("rust-fixture-secret-α").unwrap();
    let pools = CredentialPools::from_settings(&value, store).unwrap();
    for expected in value["expected"].as_array().unwrap() {
        assert_eq!(lease(&pools, 1).credential_id(), expected.as_str().unwrap());
    }
    let web = pools
        .resolve_service("web", "acme_cloud", BASE, None, 1)
        .unwrap()
        .unwrap();
    assert!(valid(&web, MARKER));
    let result = python(
        root.path(),
        r#"
import sys
sys.path.insert(0,sys.argv[1])
from security import secretstore
if secretstore.decrypt(sys.stdin.read()) != "rust-fixture-secret-α":
    raise RuntimeError("interoperability mismatch")
print("ok")
"#,
        encrypted.encoded(),
    );
    assert_eq!(String::from_utf8_lossy(&result).trim(), "ok");
}
