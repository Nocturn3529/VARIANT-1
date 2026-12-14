use super::{witness, INVALID};
use crate::catalog::{legacy::table, state::source, Catalog, Storage};
use crate::kernel::catalog_runtime;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

fn category(name: &str) -> bool {
    matches!(name, "build" | "explore" | "operate")
}

fn transitions(db: &Connection, chat: &str, before: &Value, after: &Value) -> Result<Value> {
    let mut revision = before["mount_revision"].as_u64().context(INVALID)?;
    let last = after["mount_revision"].as_u64().context(INVALID)?;
    let mut prior = before["selected_category_id"]
        .as_str()
        .context(INVALID)?
        .to_owned();
    let release = after["catalog_release_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .context(INVALID)?;
    ensure!(
        (category(&prior) && revision > 0 || prior.is_empty() && revision == 0)
            && revision < last
            && last - revision <= 256
            && last < i64::MAX as u64
            && table(db, "astb_mount_history")?,
        INVALID
    );
    let mut query = db.prepare(
        "SELECT mount_revision,category_id,catalog_release_id,reason FROM astb_mount_history
         WHERE chat_id = ?1 COLLATE BINARY AND mount_revision > ?2 ORDER BY mount_revision LIMIT 257")?;
    let mut rows = query.query(params![chat, revision])?;
    let mut chain = Vec::new();
    while let Some(row) = rows.next()? {
        let step: u64 = row.get(0)?;
        let name: String = row.get(1)?;
        let reason: String = row.get(3)?;
        ensure!(
            step == revision + 1
                && step <= last
                && category(&name)
                && name != prior
                && row.get_ref(2)?.as_str()? == release
                && (reason == "model_select"
                    || (reason == "host_ranked_auto_select" && revision == 0)),
            INVALID
        );
        chain.push(json!([step, name, reason]));
        revision = step;
        prior = name;
    }
    ensure!(
        revision == last && after["selected_category_id"] == prior,
        INVALID
    );
    Ok(chain.into())
}

struct Change {
    old: String,
    new: String,
    chain: Value,
    head: Value,
}

impl Catalog {
    fn changed_profile(&self, chat: &str, prior: &Value, current: &Value) -> Result<Change> {
        let store = &self.0.store;
        ensure!(store.worker && self.0.storage.is_none(), INVALID);
        let head = catalog_runtime(&store.root, chat)?.context(INVALID)?;
        ensure!(
            head["mutation_authority_revision"] == 0
                && head["overlay_revision"] == 0
                && head["mutation_write_enabled"] == false
                && head.get("active_mutation_slots").is_none()
                && [
                    "selected_category_id",
                    "mount_revision",
                    "catalog_release_id",
                    "environment_digest",
                    "graph_revision"
                ]
                .iter()
                .all(|k| head[*k] == current[*k]),
            INVALID
        );
        store.previous_record(Some(&head))?.context(INVALID)?;
        let db = store.legacy()?.context(INVALID)?;
        let chain = transitions(&db, chat, prior, current)?;
        let mut original = head.clone();
        original["selected_category_id"] = prior["selected_category_id"].clone();
        original["mount_revision"] = prior["mount_revision"].clone();
        Ok(Change {
            old: witness(chat, &original)?.stamp,
            new: witness(chat, &head)?.stamp,
            chain,
            head,
        })
    }

    pub(crate) fn review_automation_mount(
        &self,
        chat: &str,
        prior: &Value,
        current: &Value,
        authorize: impl FnOnce(Value, Value) -> Result<(Value, bool)>,
    ) -> Result<Value> {
        let change = self.changed_profile(chat, prior, current)?;
        let mut db = self.0.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Storage::require_active(&tx, chat)?;
        ensure!(
            source(&tx, self.release_id())? == self.0.layout.source,
            INVALID
        );
        if table(&tx, "mutation_authority")? {
            let dirty: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM mutation_authority WHERE chat_id=?1 AND
                  (write_enabled<>0 OR overlay_revision<>0 OR authority_revision<>0))
                 OR EXISTS(SELECT 1 FROM mutation_activation WHERE chat_id=?1)
                 OR EXISTS(SELECT 1 FROM mutation_draft WHERE chat_id=?1)",
                [chat],
                |r| r.get(0),
            )?;
            ensure!(!dirty, INVALID);
        }
        let peer = tx
            .query_row(
                "SELECT stamp,cleared,clear_nonce FROM catalog_peer WHERE chat_id=?",
                [chat],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let mounted = tx
            .query_row(
                "SELECT catalog_release_id,category_id,mount_revision,epoch,reason FROM mounts
             WHERE chat_id=? ORDER BY mount_revision DESC LIMIT 1",
                [chat],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u64>(2)?,
                        r.get::<_, u64>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let reason = format!("worker_review:{}", change.old);
        let (source, selected, revision, advance) = match (&mounted, &peer) {
            (Some((release, name, rev, epoch, why)), Some((stamp, 0, nonce))) => {
                ensure!(
                    nonce.is_empty()
                        && release == self.release_id()
                        && category(name)
                        && *rev > 0
                        && *rev < i64::MAX as u64 - 1
                        && epoch <= rev,
                    INVALID
                );
                if *stamp == change.old {
                    ("native", name.clone(), rev + 1, true)
                } else {
                    ensure!(
                        *stamp == change.new && *why == reason && rev == epoch,
                        INVALID
                    );
                    ("native", name.clone(), *rev, false)
                }
            }
            (None, None) => (
                "legacy",
                current["selected_category_id"]
                    .as_str()
                    .context(INVALID)?
                    .to_owned(),
                current["mount_revision"].as_u64().context(INVALID)?,
                false,
            ),
            _ => anyhow::bail!(INVALID),
        };
        let review = json!({"schema":"variant1.worker-review.v1","runtime_id":chat,"source":source,
            "previous_category_id":prior["selected_category_id"],"previous_mount_revision":prior["mount_revision"],
            "legacy_category_id":current["selected_category_id"],"legacy_mount_revision":current["mount_revision"],
            "selected_category_id":selected,"mount_revision":revision});
        let (envelope, approved) = authorize(
            review,
            json!([self.release_id(), change.head, change.chain, mounted, peer]),
        )?;
        if approved && advance {
            ensure!(tx.execute("UPDATE catalog_peer SET stamp=?1 WHERE chat_id=?2 AND stamp=?3 AND cleared=0 AND clear_nonce=''",
                params![change.new,chat,change.old])?==1,INVALID);
            ensure!(tx.execute("INSERT INTO mounts(chat_id,mount_revision,epoch,catalog_release_id,category_id,reason,created_at)
                VALUES(?1,?2,?2,?3,?4,?5,unixepoch())",
                params![chat,revision,self.release_id(),selected,reason])?==1,INVALID);
        }
        tx.commit()?;
        Ok(envelope)
    }
}
