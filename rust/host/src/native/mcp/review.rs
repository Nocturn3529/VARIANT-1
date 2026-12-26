//! A public digest describes a request. Only this socket's unspent, expiring
//! review can authorize it. Prior IDs can look up receipts, never dispatch.
use super::{ensure, json, Context, Result, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::Weak,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(120);

struct Ticket {
    id: String,
    binding: [u8; 32],
    scope: Weak<()>,
    until: Instant,
}

#[derive(Default)]
pub(in crate::native) struct Reviews {
    pending: Option<Ticket>,
    receipts: VecDeque<Ticket>,
}

pub(super) fn fingerprint(value: &Value) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(value)?).into())
}

impl Reviews {
    pub(super) fn issue(
        &mut self,
        subject: &Value,
        scope: Weak<()>,
        mut reply: Value,
    ) -> Result<Value> {
        ensure!(scope.strong_count() > 0, "scope");
        let id = crate::secret()?;
        reply["review_id"] = json!(id);
        reply["remaining_ms"] = json!(TTL.as_millis());
        self.pending = Some(Ticket {
            id,
            binding: fingerprint(subject)?,
            scope,
            until: Instant::now() + TTL,
        });
        Ok(reply)
    }

    pub(super) fn receipt_only(
        &mut self,
        msg: &Value,
        subject: &Value,
        scope: &Weak<()>,
        invoke: bool,
    ) -> Result<bool> {
        let binding = fingerprint(subject)?;
        let matches = |proof: &Ticket| {
            msg["review_id"] == proof.id
                && proof.scope.ptr_eq(scope)
                && proof.binding == binding
                && scope.strong_count() > 0
        };
        if invoke && self.receipts.iter().any(matches) {
            ensure!(msg["approved"] == true, "scope");
            return Ok(true);
        }
        ensure!(
            self.pending
                .as_ref()
                .is_some_and(|ticket| matches(ticket) && Instant::now() < ticket.until),
            "scope"
        );
        let ticket = self.pending.take().context("scope")?;
        // A matching decline is final, even if the caller kept the original review.
        ensure!(msg["approved"] == true, "scope");
        if invoke {
            self.receipts.truncate(31);
            self.receipts.push_front(ticket);
        } else {
            self.receipts.clear();
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn one_use_only_on_the_reviewing_socket_and_before_expiry() -> Result<()> {
        let owner = Arc::new(());
        let scope = Arc::downgrade(&owner);
        let other = Arc::new(());
        let mut reviews = Reviews::default();
        let subject = json!(["a", "call", "args", "scope", "1"]);
        let preview = reviews.issue(&subject, scope.clone(), json!({}))?;
        let mut msg = json!({"review_id":preview["review_id"],"approved":true});
        assert!(reviews
            .receipt_only(&msg, &subject, &Arc::downgrade(&other), true)
            .is_err());
        reviews.pending.as_mut().unwrap().until = Instant::now();
        assert!(reviews.receipt_only(&msg, &subject, &scope, true).is_err());
        msg["review_id"] = reviews.issue(&subject, scope.clone(), json!({}))?["review_id"].clone();
        msg["approved"] = json!(false);
        assert!(reviews.receipt_only(&msg, &subject, &scope, true).is_err());
        msg["approved"] = json!(true);
        assert!(reviews.receipt_only(&msg, &subject, &scope, true).is_err());
        msg["review_id"] = reviews.issue(&subject, scope.clone(), json!({}))?["review_id"].clone();
        assert!(!reviews.receipt_only(&msg, &subject, &scope, true)?);
        assert!(reviews.receipt_only(&msg, &subject, &scope, true)?);
        assert!(reviews
            .receipt_only(&msg, &json!(["substituted"]), &scope, true)
            .is_err());
        assert!(reviews.receipt_only(&msg, &subject, &scope, false).is_err());
        drop(owner);
        assert!(reviews.receipt_only(&msg, &subject, &scope, true).is_err());
        Ok(())
    }
}
