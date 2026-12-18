use super::{PendingTurn, Value, json};
use crate::local_models::{hex, text};

#[cfg(test)]
mod tests;

fn fields(row: &Value, allowed: &[&str]) -> bool {
    row.as_object()
        .is_some_and(|obj| obj.keys().all(|k| allowed.contains(&k.as_str())))
}

pub(crate) fn label(row: &Value, len: usize) -> Option<&str> {
    let s = row.as_str()?;
    (text(s, len * 4)
        && s.chars().count() <= len
        && s.trim() == s
        && !s.contains("://")
        && !["sk-", "ghp_", "github_pat_", "hf_", "AIza", "Bearer "]
            .iter()
            .any(|key| s.starts_with(key)))
    .then_some(s)
}

fn route(row: &Value, cloud_only: bool) -> Option<String> {
    let provider = label(&row["provider"], 200)?;
    let model = label(&row["model"], 512)?;
    if !fields(
        row,
        &[
            "mode",
            "provider",
            "model",
            "reasoning_effort",
            "reasoning_enabled",
        ],
    ) || !(row["mode"] == "cloud"
        || (!cloud_only && row["mode"] == "local" && provider == "local"))
    {
        return None;
    }
    let detail = match (row.get("reasoning_effort"), row.get("reasoning_enabled")) {
        (Some(value), None) => format!("  ·  Reasoning {}", label(value, 32)?),
        (None, Some(value)) => if value.as_bool()? {
            "  ·  Reasoning on"
        } else {
            "  ·  Reasoning off"
        }
        .to_owned(),
        (None, None) => String::new(),
        _ => return None,
    };
    Some(format!("{provider}  /  {model}{detail}"))
}

fn routes(value: &Value, cloud_only: bool) -> Option<Vec<String>> {
    let rows = value.as_array().filter(|a| a.len() <= 4)?;
    rows.iter().map(|v| route(v, cloud_only)).collect()
}

pub(crate) struct Policy {
    pub enabled: bool,
    pub attempts: u64,
    pub wait: f64,
    pub backups: Vec<String>,
    pub auxiliary: Vec<(&'static str, Vec<String>)>,
}

impl Policy {
    pub fn parse(result: &Value) -> Option<Self> {
        let profiles = ["internal_json", "internal_prose", "vision"];
        if !hex(result["revision"].as_str()?, 64)
            || result["profiles"] != json!(profiles)
            || result["capabilities"]
                != json!({"automatic_retry":false,"automatic_reroute":false,"manual_offers":true,"auxiliary_dispatch":false,"confirmation_required":true})
        {
            return None;
        }
        Self::config(&result["config"])
    }

    pub(crate) fn config(config: &Value) -> Option<Self> {
        let profiles = ["internal_json", "internal_prose", "vision"];
        let aux = &config["auxiliary_routes"];
        if !fields(
            config,
            &[
                "enabled",
                "max_attempts",
                "max_wait_seconds",
                "fallback_routes",
                "auxiliary_routes",
            ],
        ) || !fields(aux, &profiles)
        {
            return None;
        }
        let mut auxiliary = vec![];
        for (key, name) in profiles
            .into_iter()
            .zip(["Internal JSON", "Internal prose", "Vision"])
        {
            if let Some(chain) = aux.get(key) {
                let rows = routes(chain, false)?;
                if !rows.is_empty() {
                    auxiliary.push((name, rows));
                }
            }
        }
        Some(Self {
            enabled: config["enabled"].as_bool()?,
            attempts: config["max_attempts"]
                .as_u64()
                .filter(|n| (1..=12).contains(n))?,
            wait: config["max_wait_seconds"]
                .as_f64()
                .filter(|n| (0.0..=600.0).contains(n))?,
            backups: routes(&config["fallback_routes"], false)?,
            auxiliary,
        })
    }
}

pub(crate) fn failed_request(frame: &Value) -> Option<Value> {
    let run = &frame["run"];
    let session = run["session_id"].as_str()?;
    let id = run["run_id"].as_str()?;
    let manifest = frame["manifest_id"].as_str()?;
    (frame["schema"]=="variant1.model-request-manifest.v1" && frame["outcome"]=="failed"
        && run["source"]=="chat" && text(session,256) && hex(id,48) && hex(manifest.strip_prefix("mreq_")?,32))
        .then(|| json!({"type":"model:request_manifest","session_id":session,"run_id":id,"manifest_id":manifest}))
}

pub(crate) struct Offer {
    pub reason: &'static str,
    pub alternatives: Vec<String>,
    pub unavailable: usize,
    pub cooldown: u64,
    pub expanded: bool,
}

impl Offer {
    fn parse(frame: &Value) -> Option<Self> {
        if frame["automatic"] != false
            || frame["confirmation_required"] != true
            || !hex(frame["revision"].as_str()?, 64)
        {
            return None;
        }
        let reason = match (frame["status_code"].as_u64()?, frame["reason"].as_str()?) {
            (401, "authentication") => "Authentication failed",
            (402, "quota") => "Provider quota reached",
            (404, "model_unavailable") => "Model unavailable",
            (429, "rate_limit") => "Provider rate limit reached",
            _ => return None,
        };
        let cooldown = frame["cooldown_seconds"].as_u64().filter(|n| *n <= 14400)?;
        let remaining = frame["remaining_attempts"].as_u64().filter(|n| *n <= 11)?;
        let alternatives = routes(&frame["eligible"], true)?;
        let unavailable = frame["unavailable"].as_array()?;
        let total = alternatives.len() + unavailable.len();
        if total == 0 || total > 4 || (remaining == 0 && !alternatives.is_empty()) {
            return None;
        }
        let mut seen = [false; 4];
        for row in unavailable {
            let index = row["index"].as_u64().filter(|i| *i < total as u64)? as usize;
            if seen[index]
                || !matches!(
                    row["reason"].as_str()?,
                    "unavailable"
                        | "context"
                        | "cooldown"
                        | "duplicate_route"
                        | "attempt_budget_exhausted"
                        | "manual_local_selection_required"
                )
            {
                return None;
            }
            seen[index] = true;
        }
        Some(Self {
            reason,
            alternatives,
            unavailable: unavailable.len(),
            cooldown,
            expanded: false,
        })
    }
}

#[derive(Default)]
pub(crate) struct Suggestions {
    request: Option<(String, String)>,
    staged: Option<(String, String, String, Offer)>,
    pub visible: Option<Offer>,
}

impl Suggestions {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn receive(&mut self, msg: &Value, turn: Option<&PendingTurn>) {
        let Some(turn) = turn.filter(|turn| {
            !turn.stopping
                && !turn.admission.is_empty()
                && !turn.ticket.is_empty()
                && !turn.run.is_empty()
                && msg["run_id"] == turn.run
        }) else {
            return;
        };
        if msg["type"] == "model:request_manifest" {
            self.clear();
            self.request = Some((turn.run.clone(), super::string(&msg["manifest_id"])));
        } else {
            self.staged = self
                .request
                .take()
                .filter(|(run, manifest)| *run == turn.run && msg["manifest_id"] == *manifest)
                .and_then(|(run, _)| {
                    Some((
                        run,
                        turn.admission.clone(),
                        turn.ticket.clone(),
                        Offer::parse(msg)?,
                    ))
                });
        }
    }

    pub(super) fn finish(&mut self, msg: &Value, turn: &PendingTurn) {
        self.request = None;
        let staged = self.staged.take();
        if !turn.stopping
            && msg["source"] == "chat"
            && msg["status"] == "error"
            && msg["durable"] == true
            && msg["cancelled"] == false
            && msg["admission_id"] == turn.admission
            && msg["ticket_id"] == turn.ticket
        {
            self.visible = staged
                .filter(|(run, admission, ticket, _)| {
                    run == &turn.run && admission == &turn.admission && ticket == &turn.ticket
                })
                .map(|(_, _, _, offer)| offer);
        } else {
            self.visible = None;
        }
    }
}
