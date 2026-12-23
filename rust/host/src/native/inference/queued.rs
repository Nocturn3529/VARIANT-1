use super::{field, inventory, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::spawn_blocking;
use variant1_host::workspace::WorkService;

pub(in crate::native) struct QueuedRecipeReview {
    request: String,
    proof: String,
    job: String,
    recipe: String,
    fingerprint: String,
    expires: Instant,
}

pub(super) fn marked(msg: &Value) -> bool {
    ["expected_proof", "checked_proof", "proof"]
        .iter()
        .any(|k| msg.get(*k).is_some())
        || (msg["type"] == "inference:recipe:cancel"
            && ["id", "expected_instance", "expected_updated_at"]
                .iter()
                .any(|k| msg.get(*k).is_some()))
}

fn request(msg: &Value) -> Option<&str> {
    msg["request_id"]
        .as_str()
        .filter(|id| (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()))
}

pub(super) fn refusal(msg: &Value) -> Value {
    json!({"type":"error","request_id":request(msg).unwrap_or_default(),"error":"queued_recipe_unavailable"})
}

fn text(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty() && s.len() <= limit && variant1_runtime::display::text(value, limit, false) == *s
            && !s.chars().any(|c| c.is_control() || matches!(c,
                '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
    })
}

fn saved(profile: &Path, id: &str) -> Result<Value> {
    let mut rows = inventory::items(profile, "recipes.json")?
        .into_iter()
        .filter(|row| row["id"] == id);
    let row = rows.next().context("missing recipe")?;
    ensure!(rows.next().is_none(), "ambiguous recipe");
    Ok(row)
}

impl QueuedRecipeReview {
    fn offer(page: &Value, job: &Value, request: &str) -> Option<(Self, Value)> {
        let fingerprint = WorkService::queued_python_fingerprint(job)?;
        let recipe = &job["input_manifest"]["recipe"];
        let id = text(&recipe["id"], 240)?;
        let job_id = text(&job["job_id"], 240)?;
        let name = text(&recipe["name"], 512)?;
        let runtime = text(&recipe["runtime_id"], 64)?;
        let mut rows = page["items"]
            .as_array()?
            .iter()
            .filter(|row| row["id"] == id);
        let row = rows.next()?;
        if rows.next().is_some()
            || row["status"] != "starting"
            || row["name"] != name
            || row["runtime_id"] != runtime
            || page["active_recipe_id"] != ""
            || page["process"]["ready"] != false
            || ["node_id", "remote_recipe_id"].iter().any(|k| {
                row.get(*k) != recipe.get(*k) || recipe.get(*k).is_some_and(|v| !v.is_string())
            })
        {
            return None;
        }
        let remote =
            !field(recipe, "node_id").is_empty() || !field(recipe, "remote_recipe_id").is_empty();
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let proof = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let projection = json!({"recipe_id":id,"job_id":job_id,"name":name,"runtime_id":runtime,
            "status":"queued","category":if remote {"remote"} else {"unsupported_runtime"},"proof":proof});
        Some((
            Self {
                request: request.to_owned(),
                proof,
                job: job_id.to_owned(),
                recipe: id.to_owned(),
                fingerprint,
                expires: Instant::now() + Duration::from_secs(300),
            },
            projection,
        ))
    }

    fn accepts(&self, msg: &Value, now: Instant) -> bool {
        now < self.expires
            && msg.as_object().is_some_and(|m| m.len() == 5)
            && request(msg).is_some_and(|id| id != self.request)
            && msg["type"] == "inference:recipe:cancel-queued"
            && msg["id"] == self.recipe
            && msg["job_id"] == self.job
            && msg["expected_proof"] == self.proof
    }
}

impl Native {
    pub(super) async fn describe_launches(
        &self,
        peer: &mut Peer,
        msg: &Value,
        page: &mut Value,
    ) -> Result<()> {
        let pending = self.pending_recipe().await?;
        self.show_launches(page, &pending)?;
        if self.trial
            || peer.pinned.is_some()
            || msg["type"] != "inference:recipes"
            || !msg.as_object().is_some_and(|m| m.len() == 2)
        {
            return Ok(());
        }
        let Some((review, display)) =
            request(msg).and_then(|id| QueuedRecipeReview::offer(page, &pending, id))
        else {
            return Ok(());
        };
        let profile = self.inference.profile.clone();
        let id = review.recipe.clone();
        let current = spawn_blocking(move || saved(&profile, &id)).await?;
        if current.is_ok_and(|row| row == pending["input_manifest"]["recipe"]) {
            page["queued_python_launch"] = display;
            peer.queued_recipe_review = Some(review);
        }
        Ok(())
    }

    pub(super) async fn cancel_queued_recipe(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let Some(review) = peer
            .queued_recipe_review
            .take()
            .filter(|r| !self.trial && peer.pinned.is_none() && r.accepts(msg, Instant::now()))
        else {
            return send(&peer.out, refusal(msg)).await;
        };
        let host = self.clone();
        let result = spawn_blocking(move || {
            let _guard = host.inference.writer.guard()?;
            let recipe = saved(&host.inference.profile, &review.recipe)?;
            host.work
                .cancel_queued_python_recipe(&review.fingerprint, &recipe, review.expires)
        })
        .await;
        let response = if matches!(result, Ok(Ok(()))) {
            json!({"type":"inference:recipe:cancelled","request_id":msg["request_id"],
                "id":msg["id"],"job_id":msg["job_id"],"checked_proof":msg["expected_proof"],"cancelled":true})
        } else {
            refusal(msg)
        };
        send(&peer.out, response).await
    }
}
