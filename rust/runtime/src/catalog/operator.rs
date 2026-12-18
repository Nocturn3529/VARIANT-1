use super::{legacy::table, releases, state, Catalog};
use crate::{
    artifacts::{canonical, ArtifactStore},
    mutation::{lifecycle::Authoring, storage::Storage},
    mutation_worker::MutationWorkerClient,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const PRIVATE: &str = "astb.foundry.private";
pub(super) const CAPSULES: &str = "astb.foundry.releases";
const MAX_DOCUMENT: u64 = 8 * 1024 * 1024;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS catalog_release_evidence(
    evidence_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,draft_id TEXT NOT NULL,level TEXT NOT NULL,
    kind TEXT NOT NULL,evaluator_version TEXT NOT NULL,payload_ref TEXT NOT NULL,payload_sha256 TEXT NOT NULL,
    public_json TEXT NOT NULL,provenance TEXT NOT NULL,privacy_class TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS catalog_release_evidence_draft_idx
    ON catalog_release_evidence(chat_id,draft_id,level,created_at);
CREATE TABLE IF NOT EXISTS catalog_release_replay(
    replay_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,draft_id TEXT NOT NULL,cases_ref TEXT NOT NULL,
    cases_sha256 TEXT NOT NULL,evaluator_version TEXT NOT NULL,candidate_passes INTEGER NOT NULL,
    baseline_passes INTEGER NOT NULL,case_count INTEGER NOT NULL,held_out INTEGER NOT NULL,
    oracle_digest TEXT NOT NULL,status TEXT NOT NULL,execution_json TEXT NOT NULL,
    promotion_eligible INTEGER NOT NULL,evidence_id TEXT UNIQUE NOT NULL REFERENCES catalog_release_evidence(evidence_id),
    created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS catalog_release_release(
    release_id TEXT PRIMARY KEY,draft_id TEXT NOT NULL,base_catalog_release_id TEXT NOT NULL,
    content_sha256 TEXT NOT NULL UNIQUE,artifact_ref TEXT NOT NULL,evidence_digest TEXT NOT NULL,
    compatibility_json TEXT NOT NULL,rollback_release_id TEXT NOT NULL,status TEXT NOT NULL,
    approved_by TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS catalog_release_revocation(
    revocation_id TEXT PRIMARY KEY,release_id TEXT NOT NULL UNIQUE REFERENCES catalog_release_release(release_id),
    reason TEXT NOT NULL,actor TEXT NOT NULL,created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS catalog_release_pointer(
    channel TEXT PRIMARY KEY CHECK(channel IN ('candidate','canary')),release_id TEXT NOT NULL,
    previous_release_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at REAL NOT NULL
);";

pub struct CatalogReleases {
    pub(super) catalog: Catalog,
    pub(super) worker: MutationWorkerClient,
    pub(super) actor: String,
    artifacts: ArtifactStore,
    storage: Storage,
    author: Authoring,
}

pub(super) struct Candidate {
    pub draft: Value,
    pub contracts: Value,
    pub fingerprint: String,
}

pub(super) fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

pub(super) fn digest(value: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(canonical(value.clone())?)))
}

pub(super) fn label(value: &str) -> bool {
    !value.is_empty()
        && value == value.trim()
        && value.len() <= 512
        && !value.chars().any(char::is_control)
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| label(s))
        .with_context(|| format!("invalid release {key}"))
}

impl CatalogReleases {
    pub fn open(
        catalog: &Catalog,
        worker: MutationWorkerClient,
        artifacts: Arc<ArtifactStore>,
        actor: &str,
    ) -> Result<Self> {
        ensure!(label(actor), "explicit release operator required");
        {
            let db = catalog.0.store.connection()?;
            ensure!(
                table(&db, "mutation_draft")?
                    && table(&db, "mutation_operator")?
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM mutation_operator WHERE singleton=1)",
                        [],
                        |r| r.get::<_, bool>(0)
                    )?,
                "native mutation storage is required"
            );
        }
        let storage = Storage::open(&catalog.0.store.root)?;
        let author = Authoring::new(
            storage.clone(),
            worker.clone(),
            artifacts,
            catalog.mutation_slots(),
        );
        let service = Self {
            catalog: catalog.clone(),
            worker,
            artifacts: ArtifactStore::open(catalog.0.store.root.join("catalog-releases"))?,
            storage,
            author,
            actor: actor.to_string(),
        };
        service.write(|db| {
            db.execute_batch(SCHEMA)?;
            Ok(())
        })?;
        Ok(service)
    }

    pub(super) fn write<T>(&self, run: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.catalog.0.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = run(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub(super) fn draft(&self, chat: &str, id: &str) -> Result<Value> {
        ensure!(
            label(chat) && label(id) && !matches!(chat, PRIVATE | CAPSULES),
            "invalid release scope"
        );
        let mut draft = self.storage.draft(chat, id)?;
        draft["source"] = self.author.source(chat, &draft)?.into();
        Ok(draft)
    }

    pub(super) fn candidate(&self, db: &Connection, chat: &str, id: &str) -> Result<Candidate> {
        let draft = self.draft(chat, id)?;
        let generation = draft["generation"].as_u64().context("missing generation")?;
        let lease = self.storage.lease(chat, generation, true)?;
        let operator_revision: u64 = db.query_row(
            "SELECT revision FROM mutation_operator WHERE singleton=1 AND allowed=1",
            [],
            |r| r.get(0),
        )?;
        let release = self.catalog.release_id();
        ensure!(
            draft["catalog_release_id"] == release
                && lease.catalog_release_id == release
                && draft["epoch"] == lease.epoch
                && draft["authority_revision"] == lease.revision
                && state::source(db, release)? == self.catalog.0.layout.source,
            "stale catalog release or mutation authority"
        );
        let contracts = self.author.contracts(&lease, &draft)?;
        for dep in draft["dependencies"]
            .as_array()
            .context("invalid draft dependencies")?
        {
            ensure!(
                &contracts[field(dep, "proxy")?] == dep,
                "stale capsule dependency"
            );
        }
        let fingerprint = digest(&json!({
            "chat_id":chat,"draft_id":id,"catalog_release_id":release,"epoch":lease.epoch,
            "generation":generation,"authority_revision":lease.revision,"overlay_revision":lease.overlay_revision,
            "operator_revision":operator_revision,"capsule_sha256":digest(&Self::prototype(&draft))?
        }))?;
        Ok(Candidate {
            draft,
            contracts,
            fingerprint,
        })
    }

    pub(super) fn put(&self, value: &Value, kind: &str, scope: &str) -> Result<(String, String)> {
        let data = canonical(value.clone())?;
        ensure!(
            data.len() as u64 <= MAX_DOCUMENT,
            "catalog release document too large"
        );
        let reference = self
            .artifacts
            .put_bytes(&data, "application/json", kind, scope)?;
        let sha = format!("{:x}", Sha256::digest(&data));
        ensure!(
            reference == format!("artifact://sha256/{sha}"),
            "release artifact mismatch"
        );
        Ok((reference, sha))
    }

    pub(super) fn read(&self, reference: &str, sha: &str, scope: &str) -> Result<Value> {
        ensure!(
            reference == format!("artifact://sha256/{sha}"),
            "release artifact mismatch"
        );
        let bytes = self
            .artifacts
            .read_bytes_bounded(reference, scope, MAX_DOCUMENT)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn status(&self, chat: &str, draft: &str, limit: usize) -> Result<Value> {
        let mut db = self.catalog.0.store.connection()?;
        let tx = db.transaction()?;
        let mut value = releases::status(Some(&tx), chat, draft, limit)?;
        value["channel_revisions"] = json!({
            "candidate": Self::pointer(&tx,"candidate")?.revision,
            "canary":Self::pointer(&tx,"canary")?.revision,
        });
        Ok(value)
    }
}
