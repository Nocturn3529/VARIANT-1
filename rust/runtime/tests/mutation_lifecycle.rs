use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};
use variant1_runtime::{
    artifacts::ArtifactStore,
    bridge::Cancellation,
    catalog::Catalog,
    mutation::{
        lifecycle::{error_code, Authoring},
        storage::{Lease, Storage},
    },
    mutation_worker::MutationWorkerClient,
};

const CHAT: &str = "test";
const GENERATION: u64 = 73;

struct Setup {
    root: tempfile::TempDir,
    store: Storage,
    author: Authoring,
}

impl Setup {
    fn new() -> Result<Option<Self>> {
        let app = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let python = app.join(if cfg!(windows) {
            "backend/.venv/Scripts/python.exe"
        } else {
            "backend/.venv/bin/python"
        });
        if !python.is_file() {
            eprintln!("Skipping mutation lifecycle tests without configured CPython");
            return Ok(None);
        }
        let root = tempfile::tempdir()?;
        let worker = MutationWorkerClient::source(app, &root.path().join("workers"))?;
        let mut specs = vec![
            json!({"category_id":"build","position":1,"status":"seed","alias":"read_file",
                "signature":"read_file(path, limit=5)","description":"Read a file","effect_class":"read",
                "params":{"path":{"type":"string","required":true},"limit":{"type":"integer","default":5}}}),
            json!({"category_id":"build","position":6,"status":"seed","alias":"artifacts",
                "methods":[{"alias":"blob","operation":"blob","signature":"blob(ref)","params":{"ref":{"type":"string","required":true}}}]}),
        ];
        let catalog = Catalog::open(root.path(), specs.clone())?;
        catalog.mount(CHAT, "build", GENERATION)?;
        specs.push(json!({"category_id":"build","position":7,"status":"vacant"}));
        for descriptor in &mut specs {
            descriptor["slot_id"] = json!(format!(
                "{}/build/{}",
                catalog.release_id(),
                descriptor["position"]
            ));
        }
        let store = Storage::open(root.path())?;
        store.observe_generation(CHAT, GENERATION)?;
        store.set_authority(CHAT, true, 0, "test")?;
        let cas = Arc::new(ArtifactStore::open(root.path().join("cas"))?);
        let author = Authoring::new(store.clone(), worker, cas, specs);
        Ok(Some(Self {
            root,
            store,
            author,
        }))
    }

    fn lease(&self) -> Result<Lease> {
        self.store.lease(CHAT, GENERATION, true)
    }

    fn roots(&self) -> Vec<String> {
        vec![self.root.path().to_string_lossy().into_owned()]
    }

    async fn run(&self, action: &str, args: &Value) -> Result<Value> {
        self.author
            .execute(
                &self.lease()?,
                action,
                args,
                &self.roots(),
                Arc::new(|_| Ok(())),
                &Cancellation::default(),
            )
            .await
    }
}

fn proposal() -> Value {
    json!({
        "kind":"create","slot":"7","alias":"inspect","purpose":"Lookup a path",
        "schema":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]},
        "source":"def run(arguments):\n    return tools.read_file(arguments['path'])",
        "tests":[{"arguments":{"path":"x"},"mocks":{"read_file":"example"},"expected":"different"}]
    })
}

#[tokio::test]
async fn proposal_validation_model_tests_and_authoritative_examples_are_distinct() -> Result<()> {
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let lease = f.lease()?;
    let proposed = f.run("propose", &proposal()).await?;
    let id = proposed["draft_id"].as_str().unwrap();
    let draft = f.store.draft(CHAT, id)?;
    assert_eq!(
        draft["slot_id"],
        format!("{}/build/7", lease.catalog_release_id)
    );
    assert_eq!(draft["dependencies"][0]["proxy"], "tools.read_file");
    assert!(draft.get("source").is_none());
    assert_eq!(f.author.source(CHAT, &draft)?, proposal()["source"]);
    assert!(f.author.source("other", &draft).is_err());
    let args = json!({"draft_id":id});
    let receipt = f.run("validate", &args).await?;
    assert_eq!(receipt["ok"], true);
    let tested=f.run("test",&json!({"draft_id":id,"cases":[{"arguments":{"path":"item"},"mocks":{"read_file":"target"},"expected":"target"}]})).await?;
    assert_eq!(tested["authority"], "model");
    assert_eq!(tested["ok"], true);
    assert_eq!(f.store.draft(CHAT, id)?["status"], "validated");
    let stale = f
        .run(
            "activate",
            &json!({"draft_id":id,"expected_mount_revision":lease.mount_revision+1}),
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&stale), "mount_conflict");
    let active = f.run("activate", &args).await?;
    assert_eq!(active["examples"]["passed"], 0);
    assert!(active["examples"]["failures"][0]
        .as_str()
        .unwrap()
        .contains("expected_mismatch"));
    assert_eq!(active["activated"], true);
    assert_eq!(active["first_call"]["status"], "not_requested");
    assert_eq!(active["invocation"]["call"], "tools.inspect(path)");
    let visible = f.store.draft(CHAT, id)?;
    assert_eq!(visible["host_test"]["authority"], "host");
    assert_eq!(visible["host_test"]["ok"], false);
    assert_eq!(visible["status"], "probation");
    assert_eq!(f.lease()?.mount_revision, lease.mount_revision + 1);
    Ok(())
}

#[tokio::test]
async fn direct_mutation_and_synthesis_keep_the_slot_contract_and_never_run_a_first_call(
) -> Result<()> {
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let lease = f.lease()?;
    let direct = f
        .run(
            "mutate",
            &json!({
                "slot":"READ_FILE","source":"def run(arguments): return arguments['path']"
            }),
        )
        .await?;
    assert_eq!(
        direct["invocation"]["call"],
        "tools.read_file(path, limit=5)"
    );
    assert_eq!(direct["slot_version"], 1);
    let stale = f
        .author
        .execute(
            &lease,
            "validate",
            &json!({"draft_id":"anything"}),
            &[],
            Arc::new(|_| Ok(())),
            &Cancellation::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&stale), "mount_conflict");
    let mut synthesized = proposal();
    synthesized.as_object_mut().unwrap().remove("kind");
    synthesized["slot"] = json!("build:7");
    synthesized["source"] =
        json!("def run(arguments):\n    open('first-call','w').close()\n    return 3");
    synthesized["tests"] = json!([]);
    synthesized["invoke"] = json!({"path":"real"});
    let first = f.run("synthesize", &synthesized).await?;
    assert_eq!(first["activated"], true);
    assert_eq!(first["examples"]["cases"], 0);
    assert!(!f.root.path().join("first-call").exists());
    let collision = f.run("synthesize", &synthesized).await.unwrap_err();
    assert_eq!(error_code(&collision), "slot_already_active");
    let revised = f
        .run(
            "mutate",
            &json!({"slot":7,"source":"def run(arguments): return 'revised'"}),
        )
        .await?;
    assert_eq!(revised["slot_version"], 2);
    assert_eq!(revised["invocation"]["call"], first["invocation"]["call"]);
    let next = f.store.draft(CHAT, revised["draft_id"].as_str().unwrap())?;
    assert_eq!(next["declared_kind"], "revise");
    assert_eq!(next["parent_slot_version"], 1);
    let slot = first["slot_id"].as_str().unwrap();
    let mut stale = proposal();
    stale["kind"] = json!("revise");
    stale["parent"] = json!(format!("{slot}@1"));
    assert_eq!(
        error_code(&f.run("propose", &stale).await.unwrap_err()),
        "stale_mutation_target"
    );
    Ok(())
}

#[tokio::test]
async fn typed_method_shape_rejections_and_publication_rollback_observe_the_same_slot() -> Result<()>
{
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let lease = f.lease()?;
    let slot = format!("{}/build/6", lease.catalog_release_id);
    let method = json!({"slot":"artifacts","alias":"blob","kind":"method","parent":format!("{slot}@0"),
        "schema":{"type":"object","properties":{"ref":{"type":"string"}},"required":["ref"]},
        "source":"def run(arguments): return artifacts.blob(arguments['ref'])","purpose":"proxy blob",
        "tests":[{"arguments":{"ref":"ref"},"mocks":{"artifacts.blob":"mock"},"expected":"mock"}]});
    for (field, value, code) in [
        ("alias", "missing", "unknown_method"),
        ("parent", "build/1", "parent_mismatch"),
        ("alias", "lambda", "invalid_alias"),
        ("parent", "", "parent_required"),
        ("slot", "build/7", "shape_mismatch"),
    ] {
        let mut invalid = method.clone();
        invalid[field] = json!(value);
        let failure = f.run("propose", &invalid).await.unwrap_err();
        assert_eq!(error_code(&failure), code);
    }
    let outcome = f
        .author
        .execute(
            &lease,
            "propose_activate",
            &method,
            &f.roots(),
            Arc::new(|rows| {
                assert_eq!(rows[0]["methods"]["blob"]["alias"], "blob");
                bail!("projection rejected")
            }),
            &Cancellation::default(),
        )
        .await;
    assert!(outcome
        .unwrap_err()
        .to_string()
        .contains("projection rejected"));
    assert!(f.store.overlays(CHAT, None)?.is_empty());
    assert_eq!(f.lease()?.mount_revision, lease.mount_revision);
    let installed = f.run("propose_activate", &method).await?;
    assert_eq!(installed["examples"]["passed"], 1);
    assert_eq!(installed["invocation"]["call"], "artifacts.blob(ref)");
    let draft = f
        .store
        .draft(CHAT, installed["draft_id"].as_str().unwrap())?;
    let surface = f.author.contracts(&f.lease()?, &draft)?;
    assert_eq!(surface["artifacts.blob"]["ref"]["slot_version"], 0);
    Ok(())
}

#[tokio::test]
async fn mid_example_authority_revocation_stops_the_worker_before_publication() -> Result<()> {
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let mut candidate = proposal();
    candidate["source"]=json!("import time\ndef run(arguments):\n    open('started','w').close()\n    time.sleep(40)\n    return 'late'");
    let lease = f.lease()?;
    let roots = f.roots();
    let token = Cancellation::default();
    let (result, revoke) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            f.author.execute(
                &lease,
                "propose_activate",
                &candidate,
                &roots,
                Arc::new(|_| panic!("revoked mutation published")),
                &token
            ),
            async {
                while !f.root.path().join("started").exists() {
                    sleep(Duration::from_millis(10)).await
                }
                f.store.set_authority(CHAT, false, lease.revision, "test")
            }
        )
    })
    .await?;
    revoke?;
    let code = error_code(&result.unwrap_err());
    assert!(
        matches!(
            code,
            "mutation_authority_changed" | "mutation_write_disabled"
        ),
        "{code}"
    );
    assert!(f.store.overlays(CHAT, None)?.is_empty());
    assert!(fs::read_dir(f.root.path().join("workers"))?
        .next()
        .is_none());
    Ok(())
}

#[tokio::test]
async fn validation_and_activation_fail_closed_on_invalid_source_tampering_or_new_generation(
) -> Result<()> {
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let mut invalid = proposal();
    invalid["source"] = json!("async def run(arguments): pass");
    let rejected = f.run("propose", &invalid).await?;
    let id = rejected["draft_id"].as_str().unwrap();
    let validation = f.run("validate", &json!({"draft_id":id})).await?;
    assert_eq!(validation["error"]["code"], "candidate_contract_error");
    assert_eq!(f.store.draft(CHAT, id)?["status"], "rejected");
    assert!(f.run("activate", &json!({"draft_id":id})).await.is_err());
    let target = f.run("propose", &proposal()).await?;
    let id = target["draft_id"].as_str().unwrap();
    let draft = f.store.draft(CHAT, id)?;
    let hash = draft["source_sha256"].as_str().unwrap();
    let file = f
        .root
        .path()
        .join("cas")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(hash);
    fs::write(file, "def run(arguments): return 'changed'")?;
    let error = f
        .run("activate", &json!({"draft_id":id}))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "mutation_source_invalid");
    f.store.observe_generation(CHAT, GENERATION + 1)?;
    let newer = f.store.lease(CHAT, GENERATION + 1, true)?;
    let error = f
        .author
        .execute(
            &newer,
            "validate",
            &json!({"draft_id":id}),
            &f.roots(),
            Arc::new(|_| Ok(())),
            &Cancellation::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "stale_kernel_generation");
    assert!(f.store.overlays(CHAT, None)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn superseded_parent_cannot_trigger_an_old_drafts_examples() -> Result<()> {
    let Some(f) = Setup::new()? else {
        return Ok(());
    };
    let mut first = proposal();
    first["source"] =
        json!("def run(arguments):\n    open('outdated','w').close()\n    return 'old'");
    let pending = f.run("propose", &first).await?;
    let replacing = f.run("propose_activate", &proposal()).await?;
    assert_eq!(replacing["activated"], true);
    let args = json!({"draft_id":pending["draft_id"]});
    for action in ["test", "activate"] {
        let error = f.run(action, &args).await.unwrap_err();
        assert_eq!(error_code(&error), "stale_mutation_target");
    }
    assert!(!f.root.path().join("outdated").exists());
    Ok(())
}
