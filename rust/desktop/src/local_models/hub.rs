mod catalog;
#[cfg(any(test, feature = "smoke"))]
pub(crate) mod fixture;
mod removal;
#[cfg(test)]
mod tests;

use super::{hex, text};
use catalog::{Catalog, Job, Repository};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const ORIGIN: &str = "https://huggingface.co";
const UNCERTAIN: &str =
    "The host couldn’t confirm the result. Refresh local models to check the latest downloads.";
const EXPIRED: &str = "The review or file list expired. Refresh local models before continuing.";

#[derive(Default, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Page {
    #[default]
    Installed,
    Search,
    Files,
    Downloads,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Operation {
    Search,
    Files(usize),
    Download,
    Cancel(usize),
    Remove(usize),
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Files(_) => "files",
            Self::Download => "download",
            Self::Cancel(_) => "cancel",
            Self::Remove(_) => "delete",
        }
    }
}

struct Proposal {
    kind: Operation,
    action: Value,
}

struct Review {
    removal: Option<removal::Manifest>,
    proposal: Proposal,
    id: String,
    until: Instant,
}

struct Pending {
    request: String,
    sent: Instant,
    proposal: Proposal,
    confirmation: Option<(String, bool)>,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub serial: u64,
    pub page: Page,
    pub query: String,
    pub use_key: bool,
    pub results: Option<Vec<Repository>>,
    pub catalog: Option<Catalog>,
    pub jobs: Vec<Job>,
    removals: Vec<removal::Target>,
    pub notice: Option<&'static str>,
    pub blocked: bool,
    revision: String,
    pending: Option<Pending>,
    review: Option<Review>,
}

impl Panel {
    pub(super) fn parse(data: &Value) -> Option<Self> {
        let capability = &data["hub_review"];
        let revision = capability["credential_revision"].as_str()?;
        let saved = capability["saved_key_available"].as_bool()?;
        let supported = data["supported_actions"].as_array()?;
        if capability["schema"] != "variant1.hub.v1"
            || capability["origin"] != ORIGIN
            || !(if saved {
                hex(revision, 64)
            } else {
                revision.is_empty()
            })
            || !["search", "files", "download", "cancel"]
                .iter()
                .all(|op| supported.iter().any(|v| v == op))
        {
            return None;
        }
        let rows = data["jobs"].as_array()?;
        if rows.len() > 1000 {
            return None;
        }
        let mut jobs = vec![];
        let mut seen = std::collections::HashSet::new();
        for row in rows.iter().rev() {
            let Some(job) = Job::parse(row) else {
                if row["status"] == "running" {
                    return None;
                }
                continue;
            };
            if !seen.insert(job.id.clone()) {
                return None;
            }
            jobs.push(job)
        }
        Some(Self {
            revision: revision.into(),
            removals: removal::eligible(data).unwrap_or_default(),
            jobs,
            ..Default::default()
        })
    }

    pub fn key_available(&self) -> bool {
        !self.revision.is_empty()
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn reviewing(&self) -> Option<(Operation, &Value)> {
        let proposal = &self.review.as_ref()?.proposal;
        Some((proposal.kind, &proposal.action))
    }

    pub fn navigate(&mut self, page: Page) {
        if self.busy() || self.review.is_some() || page == Page::Files || self.blocked {
            return;
        }
        self.use_key = false;
        self.catalog = None;
        self.notice = None;
        self.page = page;
        self.serial += 1;
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.pending = None;
        self.review = None;
        self.catalog = None;
        self.use_key = false;
        self.blocked = true;
        self.notice = Some(reason);
        self.serial += 1;
    }

    pub fn tick(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.sent) >= Duration::from_secs(45))
        {
            self.invalidate(UNCERTAIN);
        } else if self.review.as_ref().is_some_and(|r| now >= r.until)
            || self.pending.is_none() && self.catalog.as_ref().is_some_and(|c| now >= c.until)
        {
            self.invalidate(EXPIRED);
        }
    }

    pub(super) fn failed(&mut self, msg: &Value) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| msg["request_id"] == p.request)
        {
            self.invalidate(UNCERTAIN);
            return true;
        }
        false
    }

    pub fn searchable(&self) -> bool {
        let query = self.query.trim();
        text(query, 800) && !query.contains('\u{00ad}') && query.chars().count() <= 200
    }

    fn action(&self, op: Operation) -> Option<Value> {
        let mut body = match op {
            Operation::Remove(i) if self.page == Page::Installed => {
                return Some(self.removals.get(i)?.action.clone());
            }
            Operation::Search if self.page == Page::Search && self.searchable() => {
                json!({"query":self.query.trim(),"limit":20})
            }
            Operation::Files(i) if self.page == Page::Search => {
                let repo = &self.results.as_ref()?.get(i)?.repo;
                json!({"repo":repo,"revision":"main"})
            }
            Operation::Download if self.page == Page::Files => {
                let catalog = self.catalog.as_ref()?;
                json!({"repo":catalog.repo,"revision":catalog.revision,"catalog_id":catalog.id,
                    "paths":catalog.selected()?.paths()})
            }
            Operation::Cancel(i) if self.page == Page::Downloads => {
                let job = self.jobs.get(i).filter(|j| j.status == "running")?;
                return Some(json!({"operation":"cancel","job_id":job.id}));
            }
            _ => return None,
        };
        if self.use_key && !self.key_available() {
            return None;
        }
        body["operation"] = op.name().into();
        body["origin"] = ORIGIN.into();
        body["credential"] = if self.use_key { "saved" } else { "anonymous" }.into();
        body["credential_revision"] = if self.use_key {
            self.revision.as_str()
        } else {
            ""
        }
        .into();
        Some(body)
    }

    pub fn propose(&mut self, kind: Operation, now: Instant) -> Option<Value> {
        self.tick(now);
        if self.busy() || self.review.is_some() || self.blocked {
            return None;
        }
        let action = self.action(kind)?;
        self.use_key = false;
        self.notice = None;
        let request = Uuid::new_v4().to_string();
        let msg = json!({"type":"local-models:review","request_id":request,"action":action});
        self.pending = Some(Pending {
            request,
            sent: now,
            proposal: Proposal { kind, action },
            confirmation: None,
        });
        self.serial += 1;
        Some(msg)
    }

    pub fn decide(&mut self, approved: bool, now: Instant) -> Option<Value> {
        self.tick(now);
        let review = self.review.take()?;
        let request = Uuid::new_v4().to_string();
        let msg = json!({"type":"local-models:confirm","request_id":request,"approved":approved,
            "review_id":review.id,"action":review.proposal.action});
        self.pending = Some(Pending {
            request,
            sent: now,
            proposal: review.proposal,
            confirmation: Some((review.id, approved)),
        });
        self.serial += 1;
        Some(msg)
    }

    pub(super) fn receive(&mut self, frame: &Value, now: Instant) {
        self.tick(now);
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| frame["request_id"] == p.request)
        {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        self.serial += 1;
        let op = if pending.confirmation.is_some() {
            "confirm"
        } else {
            "review"
        };
        if frame["type"] != "local-models:result"
            || frame["operation"] != op
            || frame["ok"] != true
            || self.accept(pending, &frame["result"], now).is_none()
        {
            self.invalidate(UNCERTAIN);
        }
    }

    fn accept(&mut self, p: Pending, result: &Value, now: Instant) -> Option<()> {
        let action = &p.proposal.action;
        let kind = p.proposal.kind;
        let id = result["review_id"].as_str()?;
        if let Some((expected, approved)) = p.confirmation {
            if expected != id
                || result["operation"] != kind.name()
                || result["approved"] != approved
            {
                return None;
            }
            let output = result.get("output")?;
            if !approved {
                return output.is_null().then_some(());
            }
            match kind {
                Operation::Search => self.results = Some(catalog::search(output)?),
                Operation::Files(_) => {
                    let catalog = Catalog::parse(output, action["repo"].as_str()?, p.sent)?;
                    if now >= catalog.until {
                        return None;
                    }
                    self.catalog = Some(catalog);
                    self.page = Page::Files;
                }
                Operation::Download => {
                    let job = Job::parse(output)?;
                    if output["request_id"] != p.request
                        || job.status != "running"
                        || output["repo"] != action["repo"]
                        || output["revision"] != action["revision"]
                        || output["paths"] != action["paths"]
                        || self.catalog.as_ref()?.selected()?.bytes != job.total_bytes
                        || self.jobs.iter().any(|other| other.id == job.id)
                    {
                        return None;
                    }
                    self.jobs.insert(0, job);
                    self.page = Page::Downloads;
                    self.catalog = None;
                    self.notice = Some(
                        "Download started. Refresh to check progress. Loading the model is a separate step.",
                    );
                }
                Operation::Cancel(_) => {
                    self.invalidate(if output["cancelled"].as_bool()? {
                        "Cancellation requested. Refresh to check the download."
                    } else {
                        "The transfer may have finished. Refresh to check the download."
                    });
                }
                Operation::Remove(_) => {
                    if output["deleted"] != action["model_id"] {
                        return None;
                    }
                    self.invalidate("Download removed. Refresh the installed models before making another change.");
                }
            }
            return Some(());
        }
        let ttl = result["remaining_ms"].as_u64()?;
        if !hex(id, 64) || result["action"] != *action || !(1..=120_000).contains(&ttl) {
            return None;
        }
        let mut until = p.sent + Duration::from_millis(ttl);
        let manifest = result.get("manifest")?;
        let mut removal = None;
        if kind == Operation::Download {
            let catalog = self.catalog.as_ref()?;
            if !catalog.selected()?.matches(manifest) {
                return None;
            }
            until = until.min(catalog.until);
        } else if let Operation::Remove(i) = kind {
            removal = Some(self.removals.get(i)?.verify(manifest)?);
        } else if !manifest.is_null() {
            return None;
        }
        if now >= until {
            return None;
        }
        self.review = Some(Review {
            removal,
            proposal: p.proposal,
            id: id.into(),
            until,
        });
        Some(())
    }
}
