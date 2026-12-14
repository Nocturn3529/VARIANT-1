use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

const STALE: &str = "continuity_policy_stale";
const UNVERIFIED: &str = "continuity_policy_unverified_change";
const LIFETIME_MS: u64 = 120_000;

pub(super) enum Edit<'a> {
    Local,
    Checked(Option<u64>),
    Reset {
        owner: &'a str,
        generation: u64,
        revision: u64,
        proof: &'a str,
    },
}

fn millis() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

struct Change<'a> {
    chat: &'a str,
    owner: &'a str,
    generation: u64,
    prior: &'a Value,
    unsigned: &'a str,
}

impl Change<'_> {
    fn signature(&self, db: &Connection, expires: u64) -> Result<Hmac<Sha256>> {
        ensure!(
            !self.owner.is_empty()
                && self.prior["mode"] == "unavailable"
                && self.prior["reason"] == UNVERIFIED
                && strict_ref(self.unsigned),
            STALE
        );
        let binding = json!([
            self.owner,
            self.generation,
            self.prior["revision"],
            self.prior["evidence_ref"],
            self.unsigned,
            crate::kernel::ledger::Ledger::durable_generation(db, self.chat)?,
            super::super::lineage::cursor(db, self.chat)?
        ]);
        mac(
            db,
            expires,
            self.chat,
            "variant1.kernel-continuity-recovery.v1",
            &binding.to_string(),
        )
    }

    fn issue(&self, db: &Connection, now: u64) -> Result<Value> {
        let expires = now.checked_add(LIFETIME_MS).context(STALE)?;
        let tag = self.signature(db, expires)?.finalize().into_bytes();
        Ok(json!({"reason":UNVERIFIED,"generation":self.generation,
            "expected_revision":self.prior["revision"].as_u64().unwrap_or_default(),
            "expires_at_ms":expires,"proof":format!("{expires}.{}",URL_SAFE_NO_PAD.encode(tag))}))
    }

    fn verify(&self, db: &Connection, proof: &str, now: u64) -> Result<()> {
        ensure!(proof.len() <= 64, STALE);
        let (deadline, signature) = proof.split_once('.').context(STALE)?;
        let expires = deadline.parse::<u64>().ok().context(STALE)?;
        ensure!(
            deadline == expires.to_string() && expires > now && expires - now <= LIFETIME_MS,
            STALE
        );
        let tag = URL_SAFE_NO_PAD.decode(signature).ok().context(STALE)?;
        self.signature(db, expires)?
            .verify_slice(&tag)
            .map_err(|_| anyhow::anyhow!(STALE))
    }
}

impl Edit<'_> {
    pub(super) fn verify(
        &self,
        db: &Connection,
        chat: &str,
        current: &Value,
        latest: Option<&str>,
    ) -> Result<()> {
        let prior = &current["override"];
        let active = prior["revision"].as_u64().unwrap_or_default();
        match self {
            Self::Local => (),
            Self::Checked(expected) => {
                ensure!(
                    prior["mode"] != "unavailable" && expected.is_none_or(|n| n == active),
                    STALE
                );
            }
            Self::Reset {
                owner,
                generation,
                revision,
                proof,
            } => {
                ensure!(*revision == active, STALE);
                Change {
                    chat,
                    owner,
                    generation: *generation,
                    prior,
                    unsigned: latest.context(STALE)?,
                }
                .verify(db, proof, millis()?)?;
            }
        }
        Ok(())
    }
}

impl CapsuleStore<'_> {
    pub(in crate::kernel) fn policy_review(
        &self,
        chat: &str,
        owner: &str,
        generation: u64,
        policy: &Value,
    ) -> Result<Option<Value>> {
        let prior = &policy["override"];
        if prior["reason"] != UNVERIFIED {
            return Ok(None);
        }
        let db = self.continuity_db()?;
        let Some(latest) = self.latest_policy_ref(chat)? else {
            return Ok(None);
        };
        if self.policy_document(&db, chat, Some(&latest))?.as_ref() != Some(prior) {
            return Ok(None);
        }
        let change = Change {
            chat,
            owner,
            generation,
            prior,
            unsigned: &latest,
        };
        Ok(Some(change.issue(&db, millis()?)?))
    }

    pub(in crate::kernel) fn configure_checked(
        &self,
        chat: &str,
        options: &Value,
        expected: Option<u64>,
    ) -> Result<Value> {
        self.edit_policy(chat, options, Edit::Checked(expected))
    }

    pub(in crate::kernel) fn reset_unverified(
        &self,
        chat: &str,
        owner: &str,
        generation: u64,
        revision: u64,
        proof: &str,
    ) -> Result<Value> {
        self.edit_policy(
            chat,
            &json!({
                "checkpoint_enabled":false, "restore_on_boot":false,
                "configured_by":{"kind":"user","id":"local"}
            }),
            Edit::Reset {
                owner,
                generation,
                revision,
                proof,
            },
        )
    }
}

#[cfg(test)]
mod tests;
