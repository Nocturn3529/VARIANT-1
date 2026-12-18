use super::{state::source, Catalog, Storage};
use crate::kernel::catalog_runtime;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

fn current(db: &Connection, chat: &str) -> Result<Option<(String, u64, u64)>> {
    Ok(db.query_row("SELECT catalog_release_id,mount_revision,epoch FROM mounts WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1",
        [chat],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
}

impl Catalog {
    pub fn retire_chat(&self, chat: &str) -> Result<usize> {
        let mut db = self.0.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = Storage::retire_state(&tx, chat)?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn reset(&self, chat: &str, generation: u64) -> Result<Value> {
        let previous = self.mount(chat, "", generation)?;
        self.reset_checked(chat, generation, self.release_id(), previous.revision)
    }

    pub fn reset_checked(
        &self,
        chat: &str,
        generation: u64,
        expected_release_id: &str,
        expected_mount_revision: u64,
    ) -> Result<Value> {
        ensure!(
            !chat.trim().is_empty() && !chat.contains('\0'),
            "invalid chat identifier"
        );
        ensure!(
            generation > 0 && generation < i64::MAX as u64,
            "invalid kernel generation"
        );
        let (revision, reset) = {
            let mut db = self.0.store.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (prior, before, epoch) =
                current(&tx, chat)?.context("stale category mount: no native mount")?;
            ensure!(
                prior == self.release_id()
                    && prior == expected_release_id
                    && before == expected_mount_revision,
                "stale category mount"
            );
            ensure!(
                source(&tx, &prior)? == self.0.layout.source,
                "catalog release collision"
            );
            ensure!(
                !self.0.store.legacy_changed(&tx, chat)?
                    && self.0.store.reviewed_overlays(&tx, chat)?.is_some(),
                "stale_catalog_release: explicit structural rebase required"
            );
            let reset = if self.0.storage.is_some() {
                Storage::reset_chat(&tx, chat, generation)?
            } else {
                ensure!(!tx.table_exists(None,"mutation_activation")? || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mutation_activation WHERE chat_id=?1 AND active=1 AND epoch=?2)",
                    params![chat,epoch],|r|r.get::<_,bool>(0))?,"mutation storage is required to reset this chat");
                json!({"ok":true,"reset_slots":0,"preserved":true,"reason":"disabled_by_chat"})
            };
            let revision = reset["mount_revision"].as_u64().unwrap_or(before) + 1;
            self.0.store.acknowledge_legacy(&tx, chat)?;
            let inserted=tx.execute("INSERT INTO mounts(chat_id,mount_revision,epoch,catalog_release_id,category_id,reason,created_at)
                VALUES(?1,?2,?3,?4,'','explicit_reset',?5)",params![chat,revision,epoch,prior,now()?])?;
            ensure!(inserted == 1, "catalog reset not persisted");
            tx.commit()?;
            (revision, reset)
        };
        Ok(
            json!({"schema":"variant1.astb.mount-reset.v1","chat_id":chat,"catalog_release_id":self.release_id(),
            "category_id":"","mount_revision":revision,"mount_card":self.0.layout.card("",revision),
            "mutation":self.mutation_report(chat)?,"mutation_reset":reset}),
        )
    }

    pub fn structural_rebase(
        &self,
        chat: &str,
        expected_release_id: &str,
        expected_mount_revision: u64,
    ) -> Result<Value> {
        self.structural_rebase_checked(chat, expected_release_id, expected_mount_revision, None)
    }

    pub(crate) fn structural_rebase_checked(
        &self,
        chat: &str,
        expected_release_id: &str,
        expected_mount_revision: u64,
        expected_reason: Option<&str>,
    ) -> Result<Value> {
        ensure!(
            !chat.trim().is_empty() && !chat.contains('\0'),
            "invalid chat identifier"
        );
        let release = self.release_id();
        let mut report = {
            let mut db = self.0.store.connection()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            Storage::require_active(&tx, chat)?;
            ensure!(
                source(&tx, release)? == self.0.layout.source,
                "catalog release collision"
            );
            let active = current(&tx, chat)?;
            let legacy = active.is_none();
            let (prior, revision, _) = match active {
                Some(row) => row,
                None => {
                    let row = catalog_runtime(&self.0.store.root, chat)?
                        .context("missing mounted catalog")?;
                    (
                        row["catalog_release_id"]
                            .as_str()
                            .unwrap_or_default()
                            .into(),
                        row["mount_revision"].as_u64().unwrap_or_default(),
                        0,
                    )
                }
            };
            ensure!(
                prior == expected_release_id && revision == expected_mount_revision,
                "stale category mount"
            );
            let peer_changed = !legacy && self.0.store.legacy_changed(&tx, chat)?;
            let stale_overlay = !legacy && self.0.store.reviewed_overlays(&tx, chat)?.is_none();
            let reason = Self::rebase_reason(stale_overlay, peer_changed);
            ensure!(
                expected_reason.is_none_or(|expected| expected == reason),
                "catalog repair reason changed"
            );
            let isolate = stale_overlay || peer_changed;
            let changed = legacy || prior != release || isolate;
            let revision = revision
                .checked_add(u64::from(changed))
                .filter(|r| *r <= i64::MAX as u64)
                .context("catalog revision exhausted")?;
            let mut result = json!({"schema":"variant1.astb.structural-rebase.v1","chat_id":chat,
                "catalog_release_id":release,"mount_revision":revision,"rebased_from":prior,"changed":changed});
            if changed {
                if isolate {
                    Storage::isolate_overlays(&tx, chat, revision)?;
                    result["discarded_rows"] = 0.into();
                    result["mutation_evidence_preserved"] = true.into();
                    result["stale_mutation_overlay"] = stale_overlay.into();
                    result["legacy_catalog_changed"] = peer_changed.into();
                } else {
                    result["discarded_rows"] = Storage::discard_overlays(&tx, chat)?.into();
                }
                if !isolate && tx.table_exists(None, "mutation_authority")? {
                    tx.execute(
                        "UPDATE mutation_authority SET overlay_revision=0,
                         write_enabled=CASE WHEN ?2 THEN 0 ELSE write_enabled END,
                         authority_revision=authority_revision + CASE WHEN ?2 AND write_enabled=1 THEN 1 ELSE 0 END
                         WHERE chat_id=?1",
                        params![chat,legacy],
                    )?;
                }
                self.0.store.acknowledge_legacy(&tx, chat)?;
                let inserted=tx.execute("INSERT INTO mounts(chat_id,mount_revision,epoch,catalog_release_id,category_id,reason,created_at)
                     VALUES(?1,?2,?2,?3,'','explicit_structural_rebase',?4)",params![chat,revision,release,now()?])?;
                ensure!(
                    inserted == 1
                        && current(&tx, chat)? == Some((release.to_owned(), revision, revision)),
                    "catalog rebase not persisted"
                );
                result["mutation_state_discarded"] = (!isolate).into();
                result["mount_card"] = self.0.layout.card("", revision).into();
            }
            tx.commit()?;
            result
        };
        report["mutation"] = self.mutation_report(chat)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn reset_is_atomic_with_overlay_receipts_and_honors_frozen_slots() -> Result<()> {
        let root = tempfile::tempdir()?;
        let storage = Storage::open(root.path())?;
        let catalog = Catalog::configured(root.path(), vec![], Some(storage.clone()))?;
        catalog.mount("chat", "build", 1)?;
        storage.set_authority("chat", true, 0, "host")?;
        let lease = storage.lease("chat", 1, true)?;
        let data = json!({"slot_id":format!("{}/build/7",catalog.release_id()),"category_id":"build","position":7,
             "declared_kind":"create","alias":"custom_test","purpose":"test","params":{"text":{"type":"string","required":true}},
             "parameter_order":["text"],"schema":{"type":"object"},"source_ref":"artifact://sha256/demo","source_sha256":"1".repeat(64),
             "tests":[{"arguments":{"text":"demo"}}]});
        let proposed = storage.propose(&lease, &data)?;
        let id = proposed["draft_id"].as_str().unwrap();
        storage.validated(&lease, id, &json!({"ok":true}))?;
        storage.tested(
            &lease,
            id,
            &json!({"ok":true,"authority":"host"}),
            &json!([]),
        )?;
        storage.activate(&lease, id, |_| Ok(()))?;
        let initial = catalog.snapshot("chat", 1)?;
        let observed = catalog.peek("chat")?;
        assert_eq!(observed["active_slots"], initial["active_slots"]);
        assert_eq!(
            catalog.peek_top_k("chat", "custom_test", 1)?[0]["alias"],
            "custom_test"
        );
        assert_eq!(
            observed["mutation"]["authority"]["effective_write_enabled"],
            true
        );
        assert!(!observed.to_string().contains("source_ref"));
        assert_eq!(initial["active_slots"][0]["slot_version"], 1);
        assert!(initial["mount_card"]
            .as_str()
            .unwrap()
            .contains("tools.custom_test("));
        let db = Connection::open(root.path().join("kernel-mounts.sqlite3"))?;
        let before = db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))?;
        let revision = initial["mount_revision"].as_u64().unwrap();
        assert!(catalog
            .reset_checked("chat", 99, catalog.release_id(), revision - 1)
            .is_err());
        assert!(catalog
            .reset_checked("chat", 99, "other", revision)
            .is_err());
        let snapshot = catalog.peek("chat")?;
        assert_eq!(snapshot["kernel_generation"], 1);
        assert_eq!(
            before,
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, u64>(0))?
        );
        db.execute_batch(
            "CREATE TRIGGER fail_reset BEFORE INSERT ON mounts WHEN NEW.reason='explicit_reset'
            BEGIN SELECT raise(ABORT,'simulated mount failure'); END;",
        )?;
        assert!(catalog
            .reset_checked("chat", 99, catalog.release_id(), revision)
            .is_err());
        assert_eq!(catalog.snapshot("chat", 1)?, initial);
        let receipts = || {
            db.query_row(
                "SELECT COUNT(*) FROM mutation_receipt WHERE kind='reset'",
                [],
                |row| row.get::<_, u64>(0),
            )
        };
        assert_eq!(receipts()?, 0);
        db.execute_batch("DROP TRIGGER fail_reset")?;
        storage.set_allowed(false)?;
        assert_eq!(catalog.peek("chat")?["mutation_availability"], "frozen");
        let frozen = catalog.reset("chat", 1)?;
        assert_eq!(frozen["mutation_reset"]["reason"], "frozen_by_host");
        let mounted = catalog.select("chat", "build")?;
        assert!(mounted["mount_card"]
            .as_str()
            .unwrap()
            .contains("tools.custom_test("));
        assert_eq!(receipts()?, 0);
        storage.set_allowed(true)?;
        let result = catalog.reset("chat", 1)?;
        assert_eq!(result["mutation_reset"]["reset_slots"], 1);
        assert_eq!(receipts()?, 1);
        assert_eq!(catalog.snapshot("chat", 1)?["active_slots"], json!([]));
        assert_eq!(
            catalog.mount("chat", "build", 1)?.document["capabilities"],
            json!([])
        );
        Ok(())
    }
}
