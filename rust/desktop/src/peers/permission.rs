use super::{
    Action, Panel, Pending, Query, Request,
    controller::{Control, Target},
    data::{Bridge, hidden},
    sessions::session_id,
};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(super) const UNCERTAIN: &str =
    "Delivery of the Grok decision is unconfirmed. Check the session and refresh the bridge.";

fn invisible(c: char) -> bool {
    hidden(c)
        || matches!(c, '\u{34f}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180e}')
}

fn label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| (1..=128).contains(&s.len()) && *s == s.trim() && !s.chars().any(invisible))
}

pub struct Choice {
    pub id: String,
    pub name: String,
    pub allow: bool,
}

impl Choice {
    fn read(raw: &Value) -> Option<Self> {
        if raw.as_object()?.len() != 3 {
            return None;
        }
        let id = session_id(&raw["optionId"]).filter(|id| !id.starts_with('-'))?;
        let name = label(&raw["name"])?;
        let allow = match raw["kind"].as_str()? {
            "allow_once" => true,
            "reject_once" => false,
            _ => return None,
        };
        Some(Self {
            id: id.into(),
            name: name.into(),
            allow,
        })
    }
}

enum Step {
    Offered(usize),
    Reviewing,
    Chosen(usize),
}

pub struct Permission {
    pub target: Target,
    pub until: Instant,
    pub tool: Zeroizing<String>,
    pub choices: Vec<Choice>,
    controller: Zeroizing<String>,
    id: Zeroizing<String>,
    step: Step,
}

pub(super) struct Receipt {
    target: Target,
    controller: Zeroizing<String>,
    permission: Zeroizing<String>,
    option: String,
}

impl Permission {
    pub(super) fn read(
        bridge: &Bridge,
        result: &Value,
        started: Instant,
        now: Instant,
    ) -> Option<Box<Self>> {
        if result["guarded_permission"] != true || result["guarded_connect"] != true {
            return None;
        }
        let [item] = result["pending_permissions"].as_array()?.as_slice() else {
            return None;
        };
        if item.as_object()?.len() != 8 {
            return None;
        }
        let until = started
            + Duration::from_millis(
                item["expires_in_ms"]
                    .as_u64()
                    .filter(|n| (1..=60_000).contains(n))?,
            );
        let id = item["permission_id"].as_str().filter(|s| hex(s, 48))?;
        let (index, row) = bridge
            .rows
            .iter()
            .enumerate()
            .find(|(_, row)| matches!(row.control, Some(Control::Disconnect(_))))?;
        let Some(Control::Disconnect(controller)) = &row.control else {
            return None;
        };
        let target = Target {
            profile: bridge.profile.clone(),
            session: row.peer.strip_prefix("grok:")?.to_owned(),
            epoch: row.epoch,
        };
        if now >= until
            || item["controller_id"] != controller.as_str()
            || item["connection_epoch"].as_u64()? != target.epoch
            || item["binding_id"] != target.binding()
            || item["session_id"] != target.session
        {
            return None;
        }
        let tool = item["tool_call"].as_str()?;
        if tool.len() > 4096
            || !tool.starts_with('{')
            || !tool.ends_with('}')
            || tool.chars().any(invisible)
        {
            return None;
        }
        let call = serde_json::from_str::<Value>(tool).ok()?;
        label(call.get("title")?)?;
        let rows = item["options"].as_array()?;
        if !(1..=2).contains(&rows.len()) {
            return None;
        }
        let mut choices = rows.iter().map(Choice::read).collect::<Option<Vec<_>>>()?;
        if let [a, b] = choices.as_slice()
            && (a.id == b.id || a.allow == b.allow)
        {
            return None;
        }
        choices.sort_by_key(|option| option.allow);
        Some(Box::new(Self {
            target,
            until,
            tool: Zeroizing::new(tool.to_owned()),
            choices,
            controller: controller.clone(),
            id: Zeroizing::new(id.to_owned()),
            step: Step::Offered(index),
        }))
    }

    pub fn selection(&self) -> Option<&Choice> {
        match self.step {
            Step::Chosen(index) => self.choices.get(index),
            _ => None,
        }
    }
}

impl Panel {
    pub fn permission_offered(&self, index: usize) -> bool {
        self.source_bridge().is_some()
            && self
                .permission
                .as_ref()
                .is_some_and(|p| matches!(p.step, Step::Offered(row) if row == index))
    }

    pub fn permission_review(&self) -> Option<&Permission> {
        self.permission
            .as_deref()
            .filter(|p| !matches!(p.step, Step::Offered(_)))
    }

    pub(super) fn review_permission(&mut self, index: usize) -> Option<Value> {
        if self.permission_offered(index) {
            let mut permission = self.permission.take()?;
            self.reset("");
            permission.step = Step::Reviewing;
            self.permission = Some(permission);
        }
        None
    }

    pub(super) fn permission_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        let permission = self.permission.as_mut()?;
        if !self.source_controls || self.page != Query::Bridge || now >= permission.until {
            return None;
        }
        match action {
            Action::Cancel => {
                self.reset("No permission decision sent. Refresh to check for pending requests.");
                None
            }
            Action::Refresh => Some(self.read(now)),
            Action::ChoosePermission(index) if matches!(permission.step, Step::Reviewing) => {
                permission.choices.get(index)?;
                permission.step = Step::Chosen(index);
                self.serial = self.serial.wrapping_add(1);
                None
            }
            Action::ConfirmPermission => {
                let option = permission.selection()?.id.clone();
                let p = self.permission.take()?;
                let mut pending = Pending::new(now);
                let cmd = json!({"type":"peers:grok:permission","request_id":pending.id,
                    "chat_id":self.chat,"binding_id":p.target.binding(),"confirmed":true,
                    "permission_id":p.id.as_str(),"option_id":option,
                    "expected_controller_id":p.controller.as_str(),
                    "expected_connection_epoch":p.target.epoch,"expected_profile_id":p.target.profile});
                pending.request = Request::AnswerPermission(Box::new(Receipt {
                    target: p.target,
                    controller: p.controller,
                    permission: p.id,
                    option,
                }));
                self.reset("");
                self.pending = Some(pending);
                Some(cmd)
            }
            _ => None,
        }
    }

    pub(super) fn permission_response(&mut self, receipt: &Receipt, result: &Value) {
        let valid = result.as_object().is_some_and(|row| row.len() == 9)
            && result["viewer_chat_id"] == self.chat
            && receipt.target.matches(result)
            && result["controller_id"] == receipt.controller.as_str()
            && result["permission_id"] == receipt.permission.as_str()
            && result["option_id"] == receipt.option
            && result["accepted"] == true;
        self.reset(if valid {
            "Decision sent to the Grok controller. Check the session for the tool outcome."
        } else {
            UNCERTAIN
        });
    }
}
