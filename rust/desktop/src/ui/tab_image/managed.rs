use super::*;
use crate::review::sha256;
use crate::{deck::attachments::MAX_BYTES, local_models::hex};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroize;

const TTL: Duration = Duration::from_secs(30);
const SCHEMA: &str = "variant1.managed-preview.v1";
const UNAVAILABLE: &str =
    "Couldn’t verify this tab. Check the managed browser for this chat, then review again.";
const STALE: &str = "The managed tab review expired. Review the tabs again.";
type Checked<T> = Result<T, &'static str>;

struct Tab {
    id: String,
    epoch: u64,
    origin: String,
    proof: Zeroizing<String>,
}

impl Tab {
    fn read(row: &Value, owner: &str) -> Checked<Self> {
        let id = row["tab_id"].as_str().ok_or(INVALID)?;
        let origin = row["origin"].as_str().ok_or(INVALID)?;
        if !fields(row, 5)
            || row["owner_chat_id"] != owner
            || !(id.strip_prefix("url:").is_some_and(|s| hex(s, 48))
                || id.strip_prefix("popup:").is_some_and(|s| hex(s, 32)))
            || origin.len() > 512
            || !url::Url::parse(origin).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.origin().ascii_serialization() == origin
            })
        {
            return Err(INVALID);
        }
        let epoch = row["document_epoch"]
            .as_u64()
            .filter(|n| (1..=1 << 52).contains(n))
            .ok_or(INVALID)?;
        Ok(Self {
            id: id.into(),
            epoch,
            origin: origin.into(),
            proof: proof(row)?,
        })
    }

    fn matches(&self, reply: &Value) -> bool {
        reply["tab_id"] == self.id
            && reply["origin"] == self.origin
            && reply["document_epoch"] == self.epoch
    }
}

fn fields(value: &Value, count: usize) -> bool {
    value.as_object().is_some_and(|m| m.len() == count)
}

fn proof(row: &Value) -> Checked<Zeroizing<String>> {
    row["proof"]
        .as_str()
        .filter(|s| hex(s, 48))
        .map(|s| Zeroizing::new(s.to_owned()))
        .ok_or(INVALID)
}

fn erase(reply: &mut Value) {
    for key in ["proof", "image_sha256", "data_b64"] {
        if let Some(Value::String(value)) = reply.get_mut(key) {
            value.zeroize()
        }
    }
    if let Some(Value::Array(rows)) = reply.get_mut("tabs") {
        for row in rows {
            if let Some(Value::String(s)) = row.get_mut("proof") {
                s.zeroize()
            }
        }
    }
}

fn preview(reply: &Value, ctx: &Context, files: &Files) -> Checked<(Stage, String)> {
    let size = [
        reply["image_width"]
            .as_u64()
            .filter(|n| (1..=3840).contains(n))
            .ok_or(INVALID)? as u32,
        reply["image_height"]
            .as_u64()
            .filter(|n| (1..=2160).contains(n))
            .ok_or(INVALID)? as u32,
    ];
    let data = reply["data_b64"].as_str().ok_or(INVALID)?;
    if reply["media_type"] != "image/png"
        || data.is_empty()
        || data.len() > MAX_BYTES.div_ceil(3) * 4
    {
        return Err(INVALID);
    }
    let bytes = Zeroizing::new(STANDARD.decode(data).map_err(|_| INVALID)?);
    let digest = sha256(&bytes);
    if bytes.len() > MAX_BYTES || reply["image_sha256"] != digest {
        return Err(INVALID);
    }
    Ok((Stage::decoding(ctx, files, bytes, Some(size))?, digest))
}

enum Step {
    Listing,
    List(Vec<Tab>),
    Capturing(Tab),
    Preview(Tab, String, Stage),
    Confirming(Tab, String, File),
}

pub(in crate::ui) struct Session {
    owner: String,
    epoch: u64,
    scoped: bool,
    revision: u64,
    expires: Instant,
    request: Option<String>,
    step: Step,
}

impl Session {
    fn open(owner: &str, epoch: u64, now: Instant, revision: Option<u64>) -> (Box<Self>, Value) {
        let session = Box::new(Self {
            owner: owner.into(),
            epoch,
            scoped: revision.is_some(),
            revision: revision.unwrap_or_default(),
            expires: now + TTL,
            request: Some(Uuid::new_v4().to_string()),
            step: Step::Listing,
        });
        let message = session.outgoing().expect("New tab inventory request");
        (session, message)
    }

    fn outgoing(&self) -> Option<Value> {
        let id = self.request.as_ref()?;
        let (kind, tab) = match &self.step {
            Step::Listing => ("browser:managed:tabs:get", None),
            Step::Capturing(tab) => ("browser:managed:capture", Some(tab)),
            Step::Confirming(tab, ..) => ("browser:managed:confirm", Some(tab)),
            _ => return None,
        };
        let mut msg = json!({"type":kind,"request_id":id,"chat_id":self.owner});
        if self.scoped {
            msg["schema"] = SCHEMA.into();
        }
        if self.scoped || tab.is_some() {
            msg["revision"] = self.revision.into();
        }
        if let Some(tab) = tab {
            msg["tab_id"] = json!(tab.id);
            msg["document_epoch"] = tab.epoch.into();
            msg["origin"] = json!(tab.origin);
            msg["proof"] = tab.proof.as_str().into();
        }
        if let Step::Confirming(_, digest, _) = &self.step {
            msg["image_sha256"] = json!(digest);
        }
        Some(msg)
    }
    fn valid(&self, app: &Desktop, now: Instant) -> Checked<()> {
        if app.deck.active != self.owner
            || app.deck.epoch != self.epoch
            || !app.can_capture_managed()
        {
            Err(INVALID)
        } else if now >= self.expires {
            Err(STALE)
        } else {
            Ok(())
        }
    }
    fn matches(&self, msg: &Value) -> bool {
        self.request
            .as_ref()
            .is_some_and(|id| msg["request_id"] == *id)
    }
    fn command(&mut self, now: Instant, action: Choice) -> Checked<Value> {
        if self.request.is_some() || now >= self.expires {
            return Err(STALE);
        }
        let old = std::mem::replace(&mut self.step, Step::Listing);
        self.step = match (old, action) {
            (Step::List(mut tabs), Choice::Capture(i)) if i < tabs.len() => {
                Step::Capturing(tabs.swap_remove(i))
            }
            (Step::Preview(tab, digest, Stage::Ready { file, .. }), Choice::Add) => {
                Step::Confirming(tab, digest, file)
            }
            _ => return Err(INVALID),
        };
        self.request = Some(Uuid::new_v4().to_string());
        self.outgoing().ok_or(INVALID)
    }
    fn receive(
        &mut self,
        msg: &Value,
        ctx: &Context,
        files: &Files,
        now: Instant,
    ) -> Checked<Option<File>> {
        if !self.matches(msg)
            || msg["chat_id"] != self.owner
            || now >= self.expires
            || msg["ok"] != true
        {
            return Err(UNAVAILABLE);
        }
        self.request = None;
        let revision = msg["revision"]
            .as_u64()
            .filter(|n| (1..1 << 53).contains(n))
            .ok_or(INVALID)?;
        if self.scoped && (msg["schema"] != SCHEMA || revision != self.revision) {
            return Err(INVALID);
        }
        let extra = usize::from(self.scoped);
        let old = std::mem::replace(&mut self.step, Step::Listing);
        match old {
            Step::Listing
                if msg["type"] == "browser:managed:tabs"
                    && fields(msg, 7 + extra)
                    && msg["expires_in_ms"] == 30000 =>
            {
                let rows = msg["tabs"]
                    .as_array()
                    .filter(|r| r.len() <= 128)
                    .ok_or(INVALID)?;
                let mut tabs = Vec::<Tab>::with_capacity(rows.len());
                for row in rows {
                    let tab = Tab::read(row, &self.owner)?;
                    if tabs.iter().any(|r| r.id == tab.id || r.proof == tab.proof) {
                        return Err(INVALID);
                    }
                    tabs.push(tab);
                }
                self.revision = revision;
                self.step = Step::List(tabs);
            }
            Step::Capturing(mut tab)
                if msg["type"] == "browser:managed:captured"
                    && fields(msg, 15 + extra)
                    && msg["expires_in_ms"] == 30000
                    && revision == self.revision
                    && tab.matches(msg) =>
            {
                let fresh = proof(msg)?;
                if fresh == tab.proof {
                    return Err(INVALID);
                }
                tab.proof = fresh;
                let (stage, digest) = preview(msg, ctx, files)?;
                self.step = Step::Preview(tab, digest, stage);
            }
            Step::Confirming(tab, digest, file)
                if msg["type"] == "browser:managed:confirmed"
                    && fields(msg, 9 + extra)
                    && revision == self.revision
                    && tab.matches(msg)
                    && msg["image_sha256"] == digest =>
            {
                return Ok(Some(file));
            }
            _ => return Err(INVALID),
        }
        self.expires = now + TTL;
        Ok(None)
    }
}

enum Choice {
    Capture(usize),
    Add,
    Cancel,
}

mod panel;
#[cfg(test)]
mod tests;
