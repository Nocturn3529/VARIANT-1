use super::{field, Request};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

static METHODS: LazyLock<Value> = LazyLock::new(|| {
    super::pages::options::methods(json!([
        {"name":"hover","description":"Move the managed pointer over this observed element once. Observe again to verify the result.","params":[],"returns":"object"},
        {"name":"click","description":"Click this observed element once.","params":[],"returns":"object"},
        {"name":"fill","description":"Replace the text. Read the field again before submitting.",
            "params":[{"name":"text","type":"str","required":true}],"returns":"object"},
        {"name":"select","description":"Choose one or more options by value or label. Read again to verify.",
            "params":[{"name":"values","type":"any","required":true}],"returns":"object"},
        {"name":"keys","description":"Send a single key or chord to this element.",
            "params":[{"name":"keys","type":"str","required":true}],"returns":"object"}
    ]))
});

fn flag(name: &str) -> u8 {
    match name {
        "click" => 1,
        "fill" => 2,
        "keys" => 4,
        "select" => 8,
        "hover" => 16,
        _ => 0,
    }
}

pub(super) fn is_input(command: &Value) -> bool {
    flag(field(command, "action")) != 0
}

pub(super) fn refusal(action: &str, result: &Value) -> Option<&'static str> {
    if result["ok"] != false || result.get("input_sent").is_some_and(|v| v != false) {
        return None;
    }
    match (result["phase"].as_str()?, result["code"].as_str()?) {
        ("element", "STALE_ELEMENT_REFERENCE") => Some("Stale element. Observe the tab again."),
        ("element", "ELEMENT_NOT_INTERACTABLE") => Some("The element cannot be interacted with."),
        ("element" | "fill", "FILL_NOT_EDITABLE") if action == "fill" => {
            Some("The element is not editable.")
        }
        ("select", "INVALID_SELECT_OPTION") if action == "select" => {
            Some("The requested option is unavailable.")
        }
        ("element", "INVALID_BROWSER_INPUT") => Some("The browser rejected the input."),
        ("keys", "UNSUPPORTED_BROWSER_KEY") if action == "keys" => {
            Some("Unsupported key. Use a single key or chord.")
        }
        _ => None,
    }
}

fn positive(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn document(reference: &str) -> Option<u64> {
    let (epoch, node) = reference.strip_prefix('b')?.split_once('-')?;
    positive(node)?;
    positive(epoch)
}

pub(super) fn split(id: &str) -> Result<(&str, &str)> {
    id.rsplit_once(':')
        .filter(|(tab, r)| !tab.is_empty() && document(r).is_some())
        .context("invalid browser element reference")
}

#[derive(Debug)]
pub(super) struct UnobservedAction;

impl std::fmt::Display for UnobservedAction {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("stale or unavailable browser element action. Observe the tab again.")
    }
}

impl std::error::Error for UnobservedAction {}

struct Observation {
    chat: String,
    tab: String,
    revision: u64,
    actions: HashMap<String, u8>,
}

#[derive(Default)]
pub(super) struct Observations(VecDeque<Observation>);

impl Observations {
    pub(super) fn forget_chat(&mut self, chat: &str) {
        self.0.retain(|item| item.chat != chat);
    }

    fn forget(&mut self, chat: &str, tab: &str) {
        self.0.retain(|item| item.chat != chat || item.tab != tab);
    }

    pub(super) fn authorize(
        &self,
        chat: &str,
        command: &Value,
        revision: Option<u64>,
    ) -> Result<()> {
        let target = field(command, "target");
        let action = flag(field(command, "action"));
        ensure!(
            self.0.iter().any(|item| {
                item.chat == chat
                    && command["tab_id"] == item.tab
                    && Some(item.revision) == revision
                    && item
                        .actions
                        .get(target)
                        .is_some_and(|flags| flags & action != 0)
            }),
            UnobservedAction
        );
        Ok(())
    }
}

impl Request<'_> {
    pub(super) fn forget_elements(&self, tab: &str) {
        let mut host = self.browser.inside.lock().unwrap();
        if host.epoch == self.epoch {
            host.observations.forget(&self.call.chat_id, tab);
        }
    }

    pub(super) fn elements(&self, tab: &str, row: &Value, raw: &Value) -> Result<Value> {
        self.forget_elements(tab);
        if raw.is_null() || raw.as_array().is_some_and(Vec::is_empty) {
            return Ok(json!([]));
        }
        let items = raw
            .as_array()
            .filter(|items| items.len() <= 1000)
            .context("invalid browser elements")?;
        let epoch = row["document_epoch"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("missing browser document")?;
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("element identity unavailable"))?;
        let revision = (u64::from_le_bytes(nonce) >> 12) + 1;
        let mut observed = Observation {
            chat: self.call.chat_id.clone(),
            tab: tab.into(),
            revision,
            actions: HashMap::new(),
        };
        let managed = self.managed_page(row);
        let mut handles = Vec::with_capacity(items.len());
        for item in items {
            let reference = field(item, "ref");
            ensure!(
                item["ref"] == reference && document(reference) == Some(epoch),
                "invalid or outdated browser document"
            );
            let offered = item["actions"]
                .as_array()
                .context("missing element actions")?;
            let methods: Vec<_> = METHODS
                .as_array()
                .unwrap()
                .iter()
                .filter(|method| {
                    (method["name"] != "hover" || managed)
                        && self.controls.accepts(field(method, "name"))
                        && item["disabled"] == false
                        && offered.contains(&method["name"])
                })
                .collect();
            let flags = methods.iter().fold(0, |v, m| v | flag(field(m, "name")));
            ensure!(
                observed.actions.insert(reference.into(), flags).is_none(),
                "ambiguous element reference"
            );
            let actions: Vec<_> = methods.iter().map(|m| &m["name"]).collect();
            let mut meta = json!({
                "owner_chat_id": self.call.chat_id, "session_id": self.session_id(),
                "target_id":tab,"tab_id":tab,"backend_ref":reference,"document_epoch":epoch,
                "role":field(item,"role").chars().take(80).collect::<String>(),
                "name":field(item,"name").chars().take(500).collect::<String>(),
                "input_type":field(item,"input_type").chars().take(64).collect::<String>(),
                "disabled":item["disabled"] != false,"actions":actions
            });
            for flag in ["checked", "selected"] {
                if let Some(value) = item[flag].as_bool() {
                    meta[flag] = value.into();
                }
            }
            let mut handle = self.handle(
                "element",
                &format!("{tab}:{reference}"),
                meta,
                &json!(methods),
            );
            handle["$variant1_handle"]["revision"] = revision.into();
            handles.push(handle);
        }
        let mut host = self.browser.inside.lock().unwrap();
        ensure!(host.epoch == self.epoch, "browser connection changed");
        host.observations.forget(&self.call.chat_id, tab);
        if host.observations.0.len() >= 128 {
            host.observations.0.pop_front();
        }
        host.observations.0.push_back(observed);
        Ok(Value::Array(handles))
    }

    pub(super) fn element_input(
        &self,
        name: &str,
        tab: &str,
        args: &Value,
        rows: &[Value],
    ) -> Result<Value> {
        let (owner, target) = split(field(self.element_handle(), "id"))?;
        let epoch = document(target).context("invalid browser element")?;
        ensure!(
            owner == tab
                && rows
                    .iter()
                    .any(|row| row["tab_id"] == tab && row["document_epoch"] == epoch),
            "stale browser document. Observe the tab again."
        );
        let mut command = json!({"action":name,"target":target,"document_epoch":epoch});
        match name {
            "click" | "hover" => (),
            "fill" => {
                command["text"] = args["text"]
                    .as_str()
                    .filter(|s| s.len() <= 262144 && !s.contains('\0'))
                    .context("invalid browser fill text")?
                    .into()
            }
            "select" => {
                command["values"] =
                    variant1_runtime::browser::controls::selection_values(&args["values"])?
            }
            "keys" => {
                command["keys"] = args["keys"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                    .context("invalid key chord")?
                    .into()
            }
            _ => bail!("unsupported element action"),
        }
        Ok(command)
    }
}
