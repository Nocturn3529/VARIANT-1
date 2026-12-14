use super::{field, Request};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use variant1_runtime::browser::controls::{selection_values, viewport, wait_command, PAGE_ACTIONS};

#[derive(Clone, Default, PartialEq)]
pub(super) struct Controls(BTreeSet<&'static str>);

impl Controls {
    pub fn parse(raw: Option<&Value>) -> Option<Self> {
        let mut actions = BTreeSet::new();
        if let Some(raw) = raw {
            let items = raw
                .as_array()
                .filter(|values| values.len() <= PAGE_ACTIONS.len())?;
            for value in items {
                let action = PAGE_ACTIONS.iter().copied().find(|s| value == *s)?;
                if !actions.insert(action) {
                    return None;
                }
            }
        }
        Some(Self(actions))
    }

    pub fn external() -> Self {
        Self(PAGE_ACTIONS.iter().copied().collect())
    }

    pub fn accepts(&self, name: &str) -> bool {
        !PAGE_ACTIONS.contains(&name) || self.0.contains(name)
    }

    pub fn names(&self) -> Value {
        json!(self.0)
    }
}

static METHODS: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {"name":"wait","description":"Wait for a CSS selector in the same document. Choose visible, hidden, attached or detached. The maximum timeout is 20000 ms.","params":[
            {"name":"selector","type":"str","required":true},
            {"name":"state","type":"str","required":false,"default":"visible"},
            {"name":"timeout_ms","type":"int","required":false,"default":5000}
        ],"returns":"object"},
        {"name":"back","description":"Go back once in this tab. Check navigated before reading the page.","params":[],"returns":"object"},
        {"name":"forward","description":"Go forward once in this tab. Check navigated before reading the page.","params":[],"returns":"object"},
        {"name":"reload","description":"Reload this page once. Read again to refresh element handles.","params":[],"returns":"object"},
        {"name":"select","description":"Choose one or more options by value or label on an observed select element.","params":[
            {"name":"element","type":"any","required":true},{"name":"values","type":"any","required":true}],"returns":"object"}
    ])
});

impl Request<'_> {
    pub(super) fn page_methods(&self, base: &Value, row: &Value) -> Value {
        if row["document_epoch"].as_u64().unwrap_or_default() == 0 {
            return base.clone();
        }
        let mut list = base.as_array().unwrap().clone();
        if let Some(navigate) = list.iter_mut().find(|m| m["name"] == "navigate") {
            let actions = self
                .controls
                .0
                .iter()
                .copied()
                .filter(|s| matches!(*s, "back" | "forward" | "reload"))
                .chain(["select"])
                .collect::<Vec<_>>();
            navigate["description"] = format!(
                    "Use a URL or action ({}). The select action sets the default for this chat without showing the tab.",
                    actions.join(", ")
                )
                .into();
            navigate["params"] = json!([{"name":"url","type":"str","required":false,"default":""},{"name":"action","type":"str","required":false,"default":""}]);
        }
        list.extend(
            METHODS
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| self.controls.accepts(field(m, "name")))
                .cloned(),
        );
        Value::Array(list)
    }

    pub(super) fn page_command(
        &self,
        name: &str,
        id: &str,
        args: &Value,
        rows: &[Value],
    ) -> Result<Value> {
        let row = rows
            .iter()
            .find(|r| r["tab_id"] == id)
            .context("Read the page to confirm the current document.")?;
        let epoch = row["document_epoch"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("Read the page to confirm the current document.")?;
        if name == "set_viewport" {
            ensure!(
                self.managed_page(row),
                "Resizing requires a verified managed page."
            );
            let size = viewport(args)?;
            let mut command = json!({"action":name, "document_epoch":epoch, "mode":size["mode"]});
            if size["mode"] == "fixed" {
                command["width"] = size["width"].clone();
                command["height"] = size["height"].clone();
            }
            return Ok(command);
        }
        if name == "wait" {
            ensure!(
                self.managed_page(row)
                    || (args.get("selector").is_some()
                        && args.get("backend_ref").is_none()
                        && args.get("condition").is_none()
                        && args.get("url").is_none()),
                "This wait requires a verified managed page."
            );
            let command = wait_command(args, epoch)?;
            if let Some(reference) = command["backend_ref"].as_str() {
                self.authorize_wait(id, reference)?;
            }
            return Ok(command);
        }
        ensure!(
            matches!(name, "back" | "forward" | "reload"),
            "Unsupported page operation."
        );
        Ok(json!({"action":name,"document_epoch":epoch}))
    }

    pub(super) fn confirm_wait(
        &self,
        args: &Value,
        prior: &Value,
        current: &Value,
        result: &Value,
    ) -> Result<()> {
        let epoch = prior["document_epoch"]
            .as_u64()
            .context("Missing wait target.")?;
        let command = wait_command(args, epoch)?;
        let condition = field(&command, "condition");
        ensure!(
            result.get("navigated").is_none_or(|v| v == false)
                && result.get("input_sent").is_none_or(|v| v == false)
                && result.get("input_receipt").is_none()
                && (condition == "url" || current["document_epoch"] == epoch),
            "Wait target changed."
        );
        if condition != "element" || command.get("backend_ref").is_some() {
            ensure!(
                self.managed_page(prior)
                    && self.managed_page(current)
                    && result["target"] == result["state"],
                "Unconfirmed managed wait."
            );
        }
        if let Some(reference) = command["backend_ref"].as_str() {
            self.authorize_wait(field(current, "tab_id"), reference)?;
        }
        let expected = match condition {
            "url" => {
                let url = &command["expected_url"];
                ensure!(
                    current["url"] == *url && result["state"]["url"] == *url,
                    "Requested URL not confirmed."
                );
                json!({"condition":"url","url":url})
            }
            "timeout" => json!({"condition":"timeout","elapsed_ms":command["timeout_ms"]}),
            _ => json!({"condition":condition,"state":command["state"]}),
        };
        ensure!(result["value"] == expected, "Wait condition not confirmed.");
        if current["document_epoch"] != epoch {
            self.forget_elements(field(current, "tab_id"));
        }
        Ok(())
    }

    pub(super) fn project_control(
        &self,
        name: &str,
        args: &Value,
        result: &Value,
        view: &mut Value,
    ) -> Result<()> {
        let field_name = match name {
            "wait" => "value",
            "set_viewport" => {
                let size = viewport(args)?;
                ensure!(
                    result["value"] == json!({"viewport":size})
                        && result["target"]["viewport"] == size
                        && result["state"]["viewport"] == size
                        && view["viewport"] == size,
                    "Browser size was not confirmed."
                );
                "value"
            }
            "select" => {
                ensure!(
                    result["value"].is_array()
                        && selection_values(&result["value"])?
                            .as_array()
                            .is_some_and(|a| a.len() == selection_values_count(&args["values"])),
                    "Selection not confirmed."
                );
                "value"
            }
            "back" | "forward" | "reload" => {
                ensure!(
                    result["navigated"].is_boolean(),
                    "Browser navigation not confirmed."
                );
                "navigated"
            }
            _ => return Ok(()),
        };
        view[field_name] = result[field_name].clone();
        view["result"][field_name] = result[field_name].clone();
        Ok(())
    }
}

fn selection_values_count(values: &Value) -> usize {
    values.as_array().map_or(1, Vec::len)
}
