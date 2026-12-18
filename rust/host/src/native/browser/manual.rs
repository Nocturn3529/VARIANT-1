use super::{external::Binding, field, secret, send, Browser, Cancellation, Host};
use crate::native::{windows, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DENY: &str = "managed_capture_unavailable";
const PREVIEW: &str = "variant1.managed-preview.v1";
const TTL: Duration = Duration::from_secs(30);

type Workspace = (PathBuf, Value);

pub(super) struct Review {
    chat: String,
    workspace: Workspace,
    nonce: String,
    revision: u64,
    expires: Instant,
    targets: Vec<Value>,
    image: Option<String>,
}

impl Browser {
    pub(in crate::native) fn clear_capture(&self, chat: &str) {
        let mut host = self.inside.lock().unwrap();
        host.revoke_trace(chat, None);
        if host
            .capture
            .as_ref()
            .is_some_and(|review| review.chat == chat)
        {
            host.capture = None;
        }
    }
}

impl Review {
    pub(super) fn forget_tab(&mut self, chat: &str, tab: &str) {
        if self.chat == chat {
            self.targets.retain(|row| row["tab_id"] != tab);
        }
    }

    fn target(&self, msg: &Value, confirm: bool) -> Result<Value> {
        ensure!(
            self.expires > Instant::now()
                && msg["revision"] == self.revision
                && msg["chat_id"] == self.chat
                && self.image.is_some() == confirm
                && self
                    .image
                    .as_ref()
                    .is_none_or(|digest| msg["image_sha256"] == *digest),
            DENY
        );
        let selected = self
            .targets
            .iter()
            .find(|row| row["proof"] == msg["proof"])
            .context(DENY)?;
        ensure!(
            ["tab_id", "document_epoch", "origin"]
                .iter()
                .all(|k| msg[*k] == selected[*k]),
            DENY
        );
        let mut target = selected.clone();
        target.as_object_mut().context(DENY)?.remove("proof");
        Ok(target)
    }

    fn matches(&self, ws: &Workspace, binding: &Binding) -> bool {
        self.workspace == *ws && self.nonce == binding.nonce
    }
}

pub(super) fn owned(host: &Host, peer: &Peer) -> bool {
    host.epoch != 0
        && host.owner == peer.id
        && host.viewed == peer.viewed
        && host
            .out
            .as_ref()
            .is_some_and(|out| out.same_channel(&peer.out) && !out.is_closed())
}

pub(super) fn request_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_.:-".contains(&v))
}

fn valid_tab(id: &str) -> bool {
    let lower_hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|v| matches!(v,b'0'..=b'9' | b'a'..=b'f'))
    };
    id.strip_prefix("url:").is_some_and(|s| lower_hex(s, 48))
        || id.strip_prefix("popup:").is_some_and(|s| lower_hex(s, 32))
}

fn checked_targets(chat: &str, result: &mut Value) -> Result<Vec<Value>> {
    let Value::Array(mut tabs) = result["tabs"].take() else {
        anyhow::bail!(DENY);
    };
    ensure!(tabs.len() <= 128, DENY);
    let mut ids = std::collections::HashSet::new();
    for row in &mut tabs {
        let id = field(row, "tab_id");
        let origin = field(row, "origin");
        let url = reqwest::Url::parse(origin)?;
        ensure!(
            row.as_object().is_some_and(|obj| obj.len() == 4)
                && row["owner_chat_id"] == chat
                && valid_tab(id)
                && row["tab_id"] == id
                && ids.insert(id.to_owned())
                && row["document_epoch"]
                    .as_u64()
                    .is_some_and(|n| (1..=1 << 52).contains(&n))
                && row["origin"] == origin
                && origin.len() <= 512
                && matches!(url.scheme(), "http" | "https")
                && url.origin().ascii_serialization() == origin,
            DENY
        );
        row["proof"] = secret()?.into();
    }
    Ok(tabs)
}

fn preview(result: &mut Value, reply: &mut Value) -> Result<String> {
    let body = result["data_b64"].take();
    let data = body
        .as_str()
        .filter(|data| data.len() <= 8_000_000)
        .context(DENY)?;
    ensure!(result["media_type"] == "image/png", DENY);
    let raw = STANDARD.decode(data)?;
    ensure!(raw.len() <= 6_000_000, DENY);
    let size = image::ImageReader::with_format(std::io::Cursor::new(&raw), image::ImageFormat::Png)
        .into_dimensions()?;
    ensure!(
        (1..=3840).contains(&size.0)
            && (1..=2160).contains(&size.1)
            && result["image_width"] == size.0
            && result["image_height"] == size.1,
        DENY
    );
    let digest = format!("{:x}", Sha256::digest(&raw));
    reply["image_sha256"] = digest.clone().into();
    reply["media_type"] = "image/png".into();
    reply["image_width"] = size.0.into();
    reply["image_height"] = size.1.into();
    reply["data_b64"] = body;
    Ok(digest)
}

enum Action {
    List,
    Capture,
    Confirm,
}

impl Action {
    fn check(&self, msg: &Value, managed_only: bool) -> Result<()> {
        let expected = match (self, managed_only) {
            (Self::List, false) => 3,
            (Self::List, true) => 5,
            (Self::Capture, _) => 8 + usize::from(managed_only),
            (Self::Confirm, _) => 9 + usize::from(managed_only),
        };
        if managed_only {
            ensure!(
                msg["schema"] == PREVIEW
                    && msg["type"] == field(msg, "type")
                    && msg["revision"]
                        .as_u64()
                        .is_some_and(|n| (1..(1 << 53)).contains(&n)),
                DENY
            );
        }
        ensure!(
            msg.as_object().is_some_and(|row| row.len() == expected)
                && msg["request_id"].as_str().is_some_and(request_id),
            DENY
        );
        Ok(())
    }

    fn reply(&self) -> &'static str {
        match self {
            Self::List => "browser:managed:tabs",
            Self::Capture => "browser:managed:captured",
            Self::Confirm => "browser:managed:confirmed",
        }
    }
}

impl Native {
    pub(in crate::native) async fn managed_capture(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let action = match field(msg, "type") {
            "browser:managed:tabs:get" => Action::List,
            "browser:managed:capture" => Action::Capture,
            "browser:managed:confirm" => Action::Confirm,
            _ => anyhow::bail!(DENY),
        };
        let mut envelope = json!({"type":action.reply(),
            "chat_id":field(msg,"chat_id"), "request_id":field(msg,"request_id")});
        if self
            .read_managed(peer, msg, action, envelope.clone())
            .await
            .is_err()
        {
            envelope["ok"] = false.into();
            envelope["error"] = DENY.into();
            send(&peer.out, envelope).await?;
        }
        Ok(())
    }

    async fn read_managed(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        action: Action,
        mut reply: Value,
    ) -> Result<()> {
        let chat = &peer.viewed;
        ensure!(
            peer.pinned.is_none() && !chat.is_empty() && msg["chat_id"] == *chat,
            DENY
        );
        let admission = Admission::reserve(self, chat, peer, "")?;
        let (epoch, managed_only, old) = {
            let host = &mut *self.browser.inside.lock().unwrap();
            ensure!(owned(host, peer), DENY);
            (host.epoch, host.managed_only, host.capture.take())
        };
        action.check(msg, managed_only)?;
        ensure!(self.interactive_chat(chat).await, DENY);
        let workspace = self.workspace(chat).await?;
        let (info, binding) = self.browser.binding(chat).await?;
        let binding = binding
            .filter(|grant| grant.selection["mode"] == "managed")
            .context(DENY)?;
        let revision = info["revision"]
            .as_u64()
            .filter(|n| (1..(1 << 53)).contains(n))
            .context(DENY)?;
        ensure!(binding.managed_epoch == managed_only.then_some(epoch), DENY);
        if managed_only {
            ensure!(msg["revision"] == revision, DENY);
            reply["schema"] = PREVIEW.into();
        }
        let mut cmd = json!({"run_id":admission.run.id,"owner_chat_id":chat});
        let mut expires = None;
        let target = match action {
            Action::List => {
                cmd["action"] = "inspect_tabs".into();
                None
            }
            Action::Capture | Action::Confirm => {
                let prior = old.context(DENY)?;
                ensure!(
                    prior.matches(&workspace, &binding) && prior.revision == revision,
                    DENY
                );
                let target = prior.target(msg, matches!(action, Action::Confirm))?;
                expires = Some(prior.expires);
                cmd["action"] = if matches!(action, Action::Capture) {
                    "preview_tab"
                } else {
                    "inspect_tab"
                }
                .into();
                for key in ["tab_id", "document_epoch", "origin"] {
                    cmd[key] = target[key].clone();
                    reply[key] = target[key].clone();
                }
                Some(target)
            }
        };
        let mut result = self
            .browser
            .external
            .runtime
            .execute_scoped(
                cmd,
                binding.selection.clone(),
                workspace.1["work_scope"].clone(),
                Cancellation::default(),
            )
            .await?;
        ensure!(
            result["ok"] == true && target.is_none_or(|t| t == result["target"]),
            DENY
        );
        reply["ok"] = true.into();
        reply["revision"] = revision.into();
        let mut next = Review {
            chat: chat.clone(),
            workspace,
            nonce: binding.nonce.clone(),
            revision,
            expires: Instant::now() + TTL,
            targets: Vec::new(),
            image: None,
        };
        match action {
            Action::List => {
                next.targets = checked_targets(chat, &mut result)?;
                reply["tabs"] = json!(next.targets);
            }
            Action::Capture => {
                next.image = Some(preview(&mut result, &mut reply)?);
                let mut selected = result["target"].take();
                let proof = secret()?;
                selected["proof"] = proof.clone().into();
                next.targets.push(selected);
                reply["proof"] = proof.into();
            }
            Action::Confirm => reply["image_sha256"] = msg["image_sha256"].clone(),
        }
        let (current, grant) = self.browser.binding(chat).await?;
        ensure!(
            info == current
                && next.matches(&self.workspace(chat).await?, &grant.context(DENY)?)
                && !*self.stopping.borrow()
                && !*admission.run.cancel.borrow()
                && !self.deletions.blocked(chat),
            DENY
        );
        let listeners = self.listeners.lock().unwrap();
        ensure!(windows::inline(&listeners, chat, &peer.id), DENY);
        let mut host = self.browser.inside.lock().unwrap();
        ensure!(
            host.epoch == epoch
                && owned(&host, peer)
                && expires.is_none_or(|end| Instant::now() < end),
            DENY
        );
        let permit = peer.out.try_reserve().map_err(|_| anyhow::anyhow!(DENY))?;
        if !matches!(action, Action::Confirm) {
            reply["expires_in_ms"] = json!(TTL.as_millis());
            next.expires = Instant::now() + TTL;
            host.capture = Some(next);
        }
        permit.send(reply);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_cannot_cross_stages_or_outlive_the_deadline() -> Result<()> {
        let mut msg = json!({"type":"browser:managed:confirm","request_id":"ok.1","chat_id":"chat",
            "revision":1,"tab_id":"url:abc","document_epoch":2,"origin":"http://localhost:1",
            "proof":"once","image_sha256":"pin"});
        let mut receipt = Review {
            chat: "chat".to_owned(),
            workspace: (PathBuf::new(), Value::Null),
            nonce: "grant".to_owned(),
            revision: 1,
            expires: Instant::now() + TTL,
            targets: vec![
                json!({"owner_chat_id":"chat","tab_id":"url:abc","document_epoch":2,
                "origin":"http://localhost:1","proof":"once"}),
            ],
            image: Some("pin".to_owned()),
        };
        Action::Confirm.check(&msg, false)?;
        let authorized = receipt.target(&msg, true)?;
        assert!(authorized.get("proof").is_none());
        assert!(receipt.target(&msg, false).is_err());
        msg["chat_id"] = "neighbor".into();
        assert!(receipt.target(&msg, true).is_err());
        msg["chat_id"] = "chat".into();
        receipt.expires = Instant::now();
        assert!(receipt.target(&msg, true).is_err());
        Ok(())
    }

    #[test]
    fn unexpected_tab_properties_or_ambiguous_targets_cannot_be_exported() -> Result<()> {
        let row = json!({"origin":"https://example.org","document_epoch":12,
            "owner_chat_id":"chat","tab_id":format!("url:{}","a".repeat(48))});
        let project = |rows| checked_targets("chat", &mut json!({"tabs":rows}));
        project(vec![row.clone()])?;
        assert!(project(vec![row.clone(), row.clone()]).is_err());
        for (field, value) in [
            ("url", json!("https://example.org/path")),
            ("origin", json!("https://name@example.org")),
            ("origin", json!("https://example.org/")),
            ("owner_chat_id", json!("neighbor")),
            ("document_epoch", json!(0)),
            ("tab_id", json!("url:invalid")),
        ] {
            let mut invalid = row.clone();
            invalid[field] = value;
            assert!(project(vec![invalid]).is_err());
        }
        Ok(())
    }
}
