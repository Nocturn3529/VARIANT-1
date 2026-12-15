use super::{
    Action, Panel, Request,
    catalog::{Book, Recipe},
};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) struct Queued {
    pub name: String,
    pub runtime: String,
    pub id: String,
    pub job: String,
    pub category: &'static str,
    pub expires: Instant,
    proof: String,
}

impl Queued {
    pub(super) fn parse(
        page: &Value,
        item: &Value,
        recipe: &Recipe,
        issued: Instant,
    ) -> Option<Self> {
        let row = &page["queued_python_launch"];
        let proof = row["proof"].as_str()?;
        let job = page["launch_job_id"].as_str()?;
        if row.as_object()?.len() != 7
            || row["status"] != "queued"
            || row["job_id"] != job
            || row["recipe_id"] != recipe.id
            || row["name"] != recipe.name
            || row["runtime_id"] != recipe.runtime
            || !hex(proof, 64)
            || page["process"]["launch_job_id"] != job
            || item["status"] != "starting"
            || recipe.local
        {
            return None;
        }
        let node = super::catalog::optional(item, "node_id")?;
        let target = super::catalog::optional(item, "remote_recipe_id")?;
        let remote = !node.is_empty() || !target.is_empty();
        let category = match row["category"].as_str()? {
            "remote" if remote => "Remote recipe",
            "unsupported_runtime" if !remote && recipe.runtime != "llamacpp" => {
                "Unsupported runtime"
            }
            _ => return None,
        };
        Some(Self {
            id: recipe.id.clone(),
            job: job.to_owned(),
            name: recipe.name.clone(),
            runtime: recipe.runtime.clone(),
            category,
            expires: issued + Duration::from_secs(300),
            proof: proof.into(),
        })
    }

    fn command(&self, book: &Book) -> Option<Value> {
        let recipe = book.rows.get(book.starting?)?;
        (!book.guarded
            && !book.busy
            && book.job == self.job
            && !recipe.local
            && recipe.id == self.id
            && recipe.name == self.name
            && recipe.runtime == self.runtime)
            .then(|| {
                json!({"type":Action::CancelQueued.command(),"job_id":self.job,
            "id":self.id,"expected_proof":self.proof})
            })
    }

    pub(super) fn accepted(&self, frame: &Value, request_id: &str) -> bool {
        frame
            == &json!({"type":Action::CancelQueued.reply(),"request_id":request_id,
            "job_id":self.job,"id":self.id,"checked_proof":self.proof,"cancelled":true})
    }
}

impl Panel {
    fn owner(&self) -> Option<(u64, &str)> {
        self.owner
            .as_ref()
            .map(|(epoch, chat)| (*epoch, chat.as_str()))
    }

    pub fn bind(&mut self, owner: Option<(u64, &str)>) {
        if self.owner() != owner {
            if self.queued().is_some()
                || self
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.request, Request::Inventory | Request::List(_)))
            {
                self.unconfirmed();
            }
            self.owner = owner.map(|(epoch, chat)| (epoch, chat.into()));
        }
    }

    pub fn queued(&self) -> Option<&Queued> {
        self.owner.as_ref()?;
        self.book.as_ref()?.queued.as_deref()
    }

    pub(super) fn queued_command(&self) -> Option<Value> {
        self.queued()?.command(self.book.as_ref()?)
    }

    pub fn permits_queued(&self, owner: Option<(u64, &str)>, cmd: &Value, now: Instant) -> bool {
        let (Some(pending), Some(mut expected)) = (&self.pending, self.queued_command()) else {
            return false;
        };
        expected["request_id"] = json!(pending.id);
        self.owner() == owner
            && self.queued().is_some_and(|q| now < q.expires)
            && matches!(pending.request, Request::Change(Action::CancelQueued))
            && now < pending.deadline
            && *cmd == expected
    }
}
