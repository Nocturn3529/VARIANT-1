use super::operator::{now, CatalogReleases};
use crate::execution_store::new_execution_id;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

#[derive(Default)]
pub(super) struct Pointer {
    pub release: String,
    previous: String,
    pub revision: u64,
}

fn update(
    db: &Connection,
    channel: &str,
    current: &Pointer,
    release: &str,
    previous: &str,
) -> Result<u64> {
    ensure!(
        current.revision < i64::MAX as u64,
        "release revision exhausted"
    );
    let revision = current.revision + 1;
    db.execute("INSERT INTO catalog_release_pointer(channel,release_id,previous_release_id,revision,updated_at)
        VALUES(?,?,?,?,?) ON CONFLICT(channel) DO UPDATE SET release_id=excluded.release_id,
        previous_release_id=excluded.previous_release_id,revision=excluded.revision,updated_at=excluded.updated_at",
        params![channel,release,previous,revision,now()?])?;
    db.execute("UPDATE catalog_release_release SET status=COALESCE(
        (SELECT 'selected_'||channel FROM catalog_release_pointer p
            WHERE p.release_id=catalog_release_release.release_id ORDER BY channel LIMIT 1),'approved_unselected')
        WHERE release_id IN (?,?) AND status<>'revoked'",params![current.release,release])?;
    Ok(revision)
}

impl CatalogReleases {
    pub(super) fn pointer(db: &Connection, channel: &str) -> Result<Pointer> {
        ensure!(
            matches!(channel, "candidate" | "canary"),
            "only candidate and canary channels are selectable"
        );
        Ok(db.query_row("SELECT release_id,previous_release_id,revision FROM catalog_release_pointer WHERE channel=?",
            [channel],|row| Ok(Pointer{release:row.get(0)?,previous:row.get(1)?,revision:row.get(2)?})).optional()?.unwrap_or_default())
    }

    fn select(&self, channel: &str, target: Option<&str>, expected_revision: u64) -> Result<Value> {
        self.write(|db|{
            let current=Self::pointer(db,channel)?;
            ensure!(current.revision==expected_revision,"stale channel revision");
            let release=target.unwrap_or(&current.previous);
            ensure!(!release.is_empty(),"catalog channel has no rollback release");
            self.available(db,release)?;
            let same=current.release==release;
            let (revision,previous)=if same {
                (current.revision,&current.previous)
            }else{
                (update(db,channel,&current,release,&current.release)?,&current.release)
            };
            Ok(json!({"channel":channel,"release_id":release,"previous_release_id":(!previous.is_empty()).then_some(previous),
                "revision":revision,"already_selected":same,"live_catalog_pointer_changed":false}))
        })
    }

    pub fn select_release(
        &self,
        release: &str,
        channel: &str,
        expected_revision: u64,
    ) -> Result<Value> {
        self.select(channel, Some(release), expected_revision)
    }

    pub fn rollback(&self, channel: &str, expected_revision: u64) -> Result<Value> {
        self.select(channel, None, expected_revision)
    }

    pub fn revoke(&self, release: &str, reason: &str) -> Result<Value> {
        ensure!(
            !release.is_empty()
                && !reason.trim().is_empty()
                && reason.len() <= 4096
                && !reason.contains('\0'),
            "revocation requires a release and reason"
        );
        self.write(|db|{
            let mut restored=json!({});
            let prior:Option<(String,String,String)>=db.query_row(
                "SELECT revocation_id,reason,actor FROM catalog_release_revocation WHERE release_id=?",
                [release],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let id = if let Some((id,prior_reason,prior_actor))=prior {
                ensure!(prior_reason==reason && prior_actor==self.actor,"release already revoked");
                id
            }else{
                let id=new_execution_id("revocation")?;
                let changed=db.execute("UPDATE catalog_release_release SET status='revoked' WHERE release_id=? AND status<>'revoked'",[release])?;
                ensure!(changed==1,"unknown or revoked catalog release");
                db.execute("INSERT INTO catalog_release_revocation(revocation_id,release_id,reason,actor,created_at)
                    VALUES(?,?,?,?,?)",params![id,release,reason,self.actor,now()?])?;
                id
            };
            for channel in ["candidate","canary"] {
                let current=Self::pointer(db,channel)?;
                if current.release==release {
                    let prior=(!current.previous.is_empty() && self.available(db,&current.previous).is_ok())
                        .then_some(current.previous.as_str());
                    update(db,channel,&current,prior.unwrap_or_default(),"")?;
                    restored[channel]=json!(prior);
                } else if current.previous==release {
                    update(db,channel,&current,&current.release,"")?;
                }
            }
            Ok(json!({"revocation_id":id,"release_id":release,"status":"revoked","reason":reason,"actor":self.actor,
                "restored_channels":restored,"live_catalog_pointer_changed":false}))
        }).context("catalog release revocation failed")
    }
}
