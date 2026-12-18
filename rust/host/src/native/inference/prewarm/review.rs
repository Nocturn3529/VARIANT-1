use super::{field, json, send, Arc, Native, Peer, Result, Value};
use crate::native::catalog::PrewarmChoice;
use anyhow::ensure;
use std::path::Path;
use std::time::{Duration, Instant};

const SCHEMA: &str = "variant1.prewarm-review.v1";
const INVALID: &str = "invalid_prewarm_request";
const STALE: &str = "prewarm_changed";
const MISSING: &str = "prewarm_unavailable";
const LIFETIME: Duration = Duration::from_secs(120);

pub(in crate::native) struct PrewarmReview {
    choice: PrewarmChoice,
    request: String,
    id: String,
    expires: Instant,
}

fn visible(path: &str) -> bool {
    path.len() <= 4096
        && Path::new(path).is_absolute()
        && variant1_runtime::display::text(&json!(path), 4096, false) == path
        && !path.chars().any(|c| c.is_control() || matches!(c,
            '\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

fn valid_request(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_graphic())
        && variant1_runtime::display::text(&json!(id), 128, false) == id
}

fn exact(msg: &Value, expected: &[&str]) -> bool {
    msg.as_object().is_some_and(|fields| {
        fields.len() == expected.len() && expected.iter().all(|key| fields.contains_key(*key))
    })
}

type Response = std::result::Result<Value, &'static str>;

impl Native {
    async fn read_prewarm(self: &Arc<Self>, peer: &mut Peer, request: &str) -> Response {
        let host = self.clone();
        let choice = tokio::task::spawn_blocking(move || host.catalog.review_prewarm())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(MISSING)?;
        let paths = choice.paths().filter(|(model, projector, binary)| {
            visible(model) && visible(binary) && (projector.is_empty() || visible(projector))
        });
        let action = if choice.enabled {
            "disable"
        } else if paths.is_some() {
            "enable"
        } else {
            "unavailable"
        };
        let (model, projector, binary) = paths.unwrap_or_default();
        let mut result = json!({"schema":SCHEMA, "enabled":choice.enabled, "action":action, "next_launch_only":true,
            "model":model,"projector":projector,"binary":binary,"review_id":"","remaining_ms":0});
        if action != "unavailable" {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| MISSING)?;
            let id = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            result["review_id"] = json!(id);
            result["remaining_ms"] = json!(LIFETIME.as_millis());
            peer.prewarm_review = Some(PrewarmReview {
                choice,
                request: request.to_owned(),
                id,
                expires: Instant::now() + LIFETIME,
            });
        }
        Ok(result)
    }

    async fn decide_prewarm(
        self: &Arc<Self>,
        peer: &Peer,
        pending: Option<PrewarmReview>,
        msg: &Value,
    ) -> Response {
        if !exact(
            msg,
            &["type", "request_id", "review_id", "enabled", "approved"],
        ) {
            return Err(INVALID);
        }
        let approved = msg["approved"].as_bool().ok_or(INVALID)?;
        let enabled = msg["enabled"].as_bool().ok_or(INVALID)?;
        let pending = pending.ok_or(STALE)?;
        if msg["request_id"] == pending.request
            || msg["review_id"] != pending.id
            || pending.choice.enabled == enabled
            || Instant::now() >= pending.expires
        {
            return Err(STALE);
        }
        if approved {
            let host = self.clone();
            let out = peer.out.clone();
            let expires = pending.expires;
            let choice = pending.choice;
            tokio::task::spawn_blocking(move || {
                host.catalog.confirm_prewarm(&choice, || {
                    ensure!(
                        !*host.stopping.borrow() && !out.is_closed() && Instant::now() < expires,
                        STALE
                    );
                    Ok(())
                })
            })
            .await
            .map_err(|_| STALE)?
            .map_err(|_| STALE)?;
        }
        Ok(
            json!({"schema":SCHEMA,"review_id":pending.id, "enabled":if approved {enabled} else {!enabled},
            "changed":approved,"next_launch_only":true}),
        )
    }

    pub(in crate::native) async fn prewarm_request(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let pending = peer.prewarm_review.take();
        let review = field(msg, "type") == "local:prewarm:review";
        let operation = if review { "review" } else { "confirm" };
        let id = msg["request_id"]
            .as_str()
            .filter(|id| valid_request(id))
            .unwrap_or("");
        let mut frame =
            json!({"type":"local:prewarm:result","operation":operation,"request_id":id,"ok":false});
        let result = if peer.pinned.is_some() {
            Err("main_deck_required")
        } else if self.trial {
            Err("trial_profile")
        } else if id.is_empty() || (review && !exact(msg, &["type", "request_id"])) {
            Err(INVALID)
        } else if *self.stopping.borrow() {
            Err(MISSING)
        } else if review {
            self.read_prewarm(peer, id).await
        } else {
            self.decide_prewarm(peer, pending, msg).await
        };
        match result {
            Ok(receipt) => {
                frame["ok"] = true.into();
                frame["result"] = receipt;
            }
            Err(code) => frame["error"] = code.into(),
        }
        send(&peer.out, frame).await
    }
}
