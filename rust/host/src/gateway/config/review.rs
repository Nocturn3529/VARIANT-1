use super::{identifier, load, paired, pairing, projection, save_policy, text, State};
use crate::gateway::Gateway;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

mod controls;
mod setup;

const REFRESH: &str =
    "Refresh Messaging and check the current pairing before making another decision.";
const LIFETIME: Duration = Duration::from_secs(120);

pub struct PairingReview {
    guard: String,
    policy: [u8; 32],
    expires: Instant,
    controls: Option<controls::Review>,
}

fn policy(state: &State, cfg: &Value) -> Result<[u8; 32]> {
    let issuers: BTreeMap<_, _> = state
        .transports
        .iter()
        .filter_map(|(name, transport)| {
            transport
                .upgrade()
                .map(|binding| (name, binding.issuer.clone()))
        })
        .collect();
    let revisions: BTreeMap<_, _> = state.credential_revisions.iter().collect();
    let bytes = serde_json::to_vec(&(
        state.policy_revision,
        &cfg["enabled"],
        &cfg["adapters"],
        &cfg["pairing"],
        revisions,
        issuers,
    ))?;
    Ok(Sha256::digest(bytes).into())
}

fn eligible(cfg: &Value, msg: &Value, revoke: bool) -> Result<()> {
    let platform = text(msg, "platform");
    let user = identifier(text(msg, "user_id"))?;
    if !revoke {
        identifier(text(msg, "request_id"))?;
        return Ok(());
    }
    ensure!(msg.get("request_id").is_none(), REFRESH);
    let list = |key: &str| cfg["pairing"][key].as_array().unwrap();
    ensure!(
        list("approved")
            .iter()
            .filter(|r| paired(r, platform, user))
            .count()
            == 1,
        REFRESH
    );
    let pending = list("pending");
    let mut matches = pending.iter().filter(|r| paired(r, platform, user));
    if let Some(row) = matches.next() {
        ensure!(matches.next().is_none(), REFRESH);
        ensure!(
            pending
                .iter()
                .filter(|r| r["platform"] == platform && r["request_id"] == row["request_id"])
                .count()
                == 1,
            REFRESH
        );
    }
    Ok(())
}

fn issue(state: &State, read_id: Option<&str>) -> Result<(Value, Option<PairingReview>)> {
    let current = load(&state.config);
    let Ok(cfg) = current else {
        return Ok((projection(state, current), None));
    };
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!(REFRESH))?;
    let policy = policy(state, &cfg)?;
    let expires = Instant::now() + LIFETIME;
    let key = read_id.and_then(|_| controls::authority(state));
    let mut reply = projection(state, Ok(cfg.clone()));
    let controls =
        read_id.and_then(|id| controls::offer(state, &cfg, id, &mut reply, expires, key).ok());
    let guard: String = random.iter().map(|b| format!("{b:02x}")).collect();
    reply["pairing_guard"] = guard.clone().into();
    Ok((
        reply,
        Some(PairingReview {
            guard,
            policy,
            expires,
            controls,
        }),
    ))
}

fn decide(state: &mut State, msg: &Value, proof: PairingReview) -> Result<Value> {
    let kind = text(msg, "type");
    let revoke = kind == "messaging:pairing:revoke";
    ensure!(
        msg["confirmed"] == true
            && msg
                .as_object()
                .is_some_and(|o| o.len() == if revoke { 6 } else { 7 }),
        REFRESH
    );
    ensure!(
        bool::from(
            proof
                .guard
                .as_bytes()
                .ct_eq(text(msg, "expected_pairing_guard").as_bytes())
        ),
        REFRESH
    );
    let mut cfg = load(&state.config)?;
    ensure!(policy(state, &cfg)? == proof.policy, REFRESH);
    eligible(&cfg, msg, revoke)?;
    pairing(&mut cfg, msg, kind)?;
    ensure!(Instant::now() < proof.expires, REFRESH);
    save_policy(state, &cfg)?;
    state.pending.send_replace(false);
    Ok(projection(state, Ok(cfg)))
}

fn request_id(value: &Value) -> Option<&str> {
    let id = value.as_str()?;
    (id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            }
        }))
    .then_some(id)
}

impl Gateway {
    pub async fn handle_operator(
        &self,
        msg: &Value,
        detached: bool,
        review: &mut Option<PairingReview>,
    ) -> Option<Vec<Value>> {
        let kind = text(msg, "type");
        if !kind.starts_with("messaging:") {
            return None;
        }
        let prior = review.take();
        let read = kind == "messaging:get";
        let control = kind == controls::COMMAND;
        let configure = kind == setup::COMMAND;
        let reason = if control || configure {
            controls::REFRESH
        } else {
            REFRESH
        };
        if !read && !control && !configure && !kind.starts_with("messaging:pairing:") {
            if msg.get("expected_policy_guard").is_some()
                || msg.get("expected_setup_guard").is_some()
            {
                return Some(vec![
                    json!({"type":"messaging:error","error":controls::REFRESH}),
                ]);
            }
            return self.handle(msg, detached).await;
        }
        let client = request_id(&msg["client_request_id"]);
        let mut reply = if detached {
            json!({"type":"messaging:error","error":"Messaging settings require the main window."})
        } else if client.is_none() && (!read || msg.get("client_request_id").is_some()) {
            json!({"type":"messaging:error","error":reason})
        } else {
            let mut request = msg.clone();
            let token = if configure {
                setup::take_secret(&mut request)
            } else {
                None
            };
            let result = self
                .run(move |state| {
                    if read {
                        issue(state, request_id(&request["client_request_id"]))
                    } else if configure {
                        let proof = prior.context(controls::REFRESH)?;
                        let decision = setup::apply(
                            state,
                            &request,
                            token,
                            proof.controls.context(controls::REFRESH)?,
                            proof.expires,
                        )?;
                        Ok((decision, None))
                    } else if control {
                        let proof = prior.context(controls::REFRESH)?;
                        let decision = controls::apply(
                            state,
                            &request,
                            proof.controls.context(controls::REFRESH)?,
                            proof.expires,
                        )?;
                        Ok((decision, None))
                    } else {
                        Ok((decide(state, &request, prior.context(REFRESH)?)?, None))
                    }
                })
                .await;
            match result {
                Ok((response, next)) => {
                    *review = next;
                    response
                }
                Err(_) => json!({"type":"messaging:error","error":reason}),
            }
        };
        if let Some(client) = client {
            reply["client_request_id"] = client.into();
        }
        Some(vec![reply])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expired_review_is_consumed_without_publishing_the_decision() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let config = profile.path().join("config");
        std::fs::create_dir(&config)?;
        let path = config.join("messaging.json");
        let original = serde_json::to_vec(&json!({"pairing":{"approved":[],"pending":[{
            "platform":"telegram","request_id":"request-7","user_id":"7"
        }]}}))?;
        std::fs::write(&path, &original)?;
        let gateway = Gateway::open(profile.path())?;
        let mut review = None;
        for expired in [true, false] {
            let read = json!({"type":"messaging:get"});
            let reply = gateway
                .handle_operator(&read, false, &mut review)
                .await
                .unwrap();
            if expired {
                review.as_mut().unwrap().expires = Instant::now();
            }
            let request = json!({
                "type":"messaging:pairing:deny", "platform":"telegram", "user_id":"7",
                "request_id":"request-7", "confirmed":true,
                "client_request_id":"aa647b5a-3ef5-4784-8e29-94e7703cc699",
                "expected_pairing_guard":reply[0]["pairing_guard"]
            });
            let decision = gateway
                .handle_operator(&request, false, &mut review)
                .await
                .unwrap();
            assert!(review.is_none());
            if expired {
                assert_eq!(decision[0]["type"], "messaging:error");
                assert_eq!(std::fs::read(&path)?, original);
            } else {
                assert_eq!(decision[0]["type"], "messaging:gateway");
                assert_eq!(load(&path)?["pairing"]["pending"], json!([]));
            }
        }
        Ok(())
    }
}
