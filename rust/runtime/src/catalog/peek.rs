use super::{
    legacy::table,
    state::{can_follow, selection},
    Catalog, Mount, Selection, Storage, PROFILE,
};
use crate::kernel::legacy_runtime;
use anyhow::{ensure, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

struct View {
    source: &'static str,
    release: String,
    generation: u64,
    overlay: u64,
    rebase: bool,
    legacy: Value,
}

impl Catalog {
    fn read_view(&self, chat: &str) -> Result<(View, Selection)> {
        let mut db = self.0.store.connection()?;
        let tx = db.transaction()?;
        Storage::require_active(&tx, chat)?;
        let current = tx
            .query_row(
                "SELECT catalog_release_id,category_id,mount_revision,epoch FROM mounts
                      WHERE chat_id=?1 ORDER BY mount_revision DESC LIMIT 1",
                [chat],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((release, selected, revision, epoch)) = current {
            let rebase = release != self.release_id()
                && !can_follow(&tx, chat, &release, self.release_id()).unwrap_or(false);
            let selection = selection(&tx, chat, &release, selected, revision, epoch, true)?;
            let (generation, overlay) = if tx.table_exists(None, "mutation_authority")? {
                tx.query_row(
                    "SELECT generation,overlay_revision FROM mutation_authority WHERE chat_id=?1",
                    [chat],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or_default()
            } else {
                (0, 0)
            };
            return Ok((
                View {
                    source: "native",
                    release,
                    generation,
                    overlay,
                    rebase,
                    legacy: Value::Null,
                },
                selection,
            ));
        }
        drop(tx);
        drop(db);
        let row = legacy_runtime(&self.0.store.root, chat)?.unwrap_or_default();
        let rebase = !row.is_null() && self.0.store.previous_selection(chat).is_err();
        let release = row["catalog_release_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if rebase { "" } else { self.release_id() })
            .to_owned();
        let selected = row["selected_category_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let revision = row["mount_revision"].as_u64().unwrap_or_default();
        let mut retained = Vec::new();
        let mut history = Vec::new();
        if !row.is_null() {
            if let Some(legacy) = self.0.store.legacy()? {
                if table(&legacy, "astb_mount_history")? {
                    history=legacy.prepare("SELECT mount_revision,catalog_release_id,category_id,reason,created_at FROM astb_mount_history
                            WHERE chat_id=?1 AND mount_revision<=?2 ORDER BY mount_revision DESC LIMIT 20")?
                        .query_map(rusqlite::params![chat,revision],|r|Ok(json!({"mount_revision":r.get::<_,u64>(0)?,
                            "catalog_release_id":r.get::<_,String>(1)?,"category_id":r.get::<_,String>(2)?,
                            "reason":r.get::<_,String>(3)?,"created_at":r.get::<_,f64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    history.reverse();
                    retained=legacy.prepare("SELECT category_id FROM astb_mount_history WHERE chat_id=?1 AND catalog_release_id=?2
                            AND category_id IN ('build','explore','operate') AND mount_revision<=?3
                            AND mount_revision>COALESCE((SELECT MAX(mount_revision) FROM astb_mount_history WHERE chat_id=?1
                               AND mount_revision<=?3 AND (catalog_release_id<>?2 OR COALESCE(category_id,'')='')),-1)
                            GROUP BY category_id ORDER BY MIN(mount_revision)")?
                        .query_map(rusqlite::params![chat,release,revision],|r|r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
                }
            }
            if !selected.is_empty() && !retained.contains(&selected) {
                retained.push(selected.clone());
            }
        }
        let selection = Selection {
            selected,
            revision,
            retained,
            history,
            epoch: 0,
            grant_epoch: 0,
            unchanged: true,
        };
        Ok((
            View {
                source: if row.is_null() { "absent" } else { "legacy" },
                release,
                generation: row["kernel_generation"].as_u64().unwrap_or_default(),
                overlay: row["overlay_revision"].as_u64().unwrap_or_default(),
                rebase,
                legacy: row,
            },
            selection,
        ))
    }

    fn preview(&self, chat: &str) -> Result<(View, Mount)> {
        ensure!(
            !chat.trim().is_empty() && !chat.contains('\0'),
            "invalid chat identifier"
        );
        let (view, selection) = self.read_view(chat)?;
        let mut mount = self.base_mount(chat, view.generation, selection);
        let mut report = self.mutation_report(chat)?;
        let overlays = if view.source == "native" && view.release == self.release_id() {
            self.0
                .storage
                .as_ref()
                .map(|s| s.overlays(chat, Some(mount.revision)))
                .transpose()?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if view.source == "legacy" {
            if let Some(state) = view.legacy["continuation_state"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                mount.document["session"]["continuation_state"] = state.into();
            }
            report["authority"]["write_enabled"] =
                (view.legacy["mutation_write_enabled"] == true).into();
            report["authority"]["authority_revision"] = view.legacy["mutation_authority_revision"]
                .as_u64()
                .unwrap_or_default()
                .into();
            report["authority"]["effective_write_enabled"] = false.into();
        }
        if view.rebase {
            report["availability"] = "stale_catalog_release".into();
            report["authority"]["effective_write_enabled"] = false.into();
        }
        mount.apply_overlays(overlays, report, view.overlay)?;
        Ok((view, mount))
    }

    pub fn peek_top_k(&self, chat: &str, query: &str, width: usize) -> Result<Value> {
        ensure!((1..=5).contains(&width), "width must be between 1 and 5");
        let (view, mount) = self.preview(chat)?;
        if view.rebase || view.release != self.release_id() {
            return Ok(json!([]));
        }
        mount.rank(query, width)
    }

    pub fn peek(&self, chat: &str) -> Result<Value> {
        let (view, mount) = self.preview(chat)?;
        let doc = &mount.document;
        let mut status = Self::status_document(doc);
        status["schema"] = "variant1.astb.catalog-status.v1".into();
        status["source"] = view.source.into();
        status["exists"] = (view.source != "absent").into();
        status["profile"] = PROFILE.into();
        status["catalog_release_id"] = view.release.clone().into();
        status["current_catalog_release_id"] = self.release_id().into();
        status["stale_catalog_release"] = (view.release != self.release_id() || view.rebase).into();
        status["rebase_required"] = view.rebase.into();
        status["rebase_hint"] = if view.rebase {
            json!({"expected_release_id":view.release,"expected_mount_revision":mount.revision,"target_release_id":self.release_id(),
                "requires_idle":true,"requires_kernel_restart":true,"reason":"stale_catalog_release"})
        } else {
            Value::Null
        };
        status["mutation"] = json!({"authority":doc["mutation"]["authority"],"availability":doc["mutation"]["availability"]});
        status["catalog_index"] = doc["catalog_index"].clone();
        if view.release != self.release_id() {
            status["catalog_content_sha256"] = Value::Null;
        }
        if view.rebase {
            status["child_outcome_available"] = false.into();
            status["mount_card"] =
                "Catalog release unavailable. An explicit rebase is required.".into();
            for row in status["catalog_index"].as_array_mut().unwrap() {
                row["enabled"] = false.into();
                row["disabled_reason"] = "stale_catalog_release".into();
            }
        }
        Ok(status)
    }
}
