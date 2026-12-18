use super::{Identity, Proposal, sha256};
use serde_json::Value;

pub struct Operation {
    id: String,
    pub label: &'static str,
    pub rows: Vec<(&'static str, String)>,
    pub share: &'static str,
    pub generation: u64,
    pub revision: u64,
}

fn exact(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|row| row.len() == keys.len() && keys.iter().all(|key| row.contains_key(*key)))
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn visible(value: &Value, blank: bool) -> bool {
    let Some(s) = value.as_str() else {
        return false;
    };
    if s.len() > 4096
        || (!blank && s.trim().is_empty())
        || s.chars().any(|c| {
            c.is_control()
                || matches!(c,
        '\u{ad}'|'\u{34f}'|'\u{61c}'|'\u{180e}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|
        '\u{2060}'..='\u{206f}'|'\u{feff}'|'\u{fffc}'|'\u{fffd}'|'\u{e0000}'..='\u{e007f}')
        })
    {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '_' | '-' | '"' | '\''))
        .collect();
    ![
        "password",
        "passwd",
        "clientsecret",
        "apikey",
        "accesstoken",
        "refreshtoken",
        "token",
        "cookie",
        "credential",
        "passcode",
        "onetimecode",
        "authorization",
        "bearer",
        "secret",
        "signature",
        "datab64",
    ]
    .iter()
    .any(|key| compact.contains(&format!("{key}=")) || compact.contains(&format!("{key}:")))
        && ![
            "bearer ",
            "basic ",
            "-----begin",
            "github_pat_",
            "ghp_",
            "glpat-",
            "data:image/",
            "ivborw0kggo",
            "/9j/4",
            "[redacted]",
            "[truncated]",
        ]
        .iter()
        .any(|term| lower.contains(term))
        && !lower.split_whitespace().any(|part| {
            [
                "sk-", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "xai-", "hf_", "aiza", "akia",
            ]
            .iter()
            .any(|prefix| part.starts_with(prefix))
                || (part.starts_with("eyj") && part.matches('.').count() >= 2)
                || part.split_once("://").is_some_and(|(_, rest)| {
                    rest.split('/').next().is_some_and(|s| s.contains('@'))
                })
        })
}
fn point(v: &Value, x: &str, y: &str) -> Option<String> {
    let x = i32::try_from(v[x].as_u64()?).ok()?;
    let y = i32::try_from(v[y].as_u64()?).ok()?;
    Some(format!("({x}, {y})"))
}

impl Operation {
    fn details(&mut self, action: &str, d: &Value) -> Option<()> {
        if !exact(
            d,
            &[
                "window",
                "view_id",
                "target",
                "input",
                "include_text",
                "include_screenshot",
            ],
        ) || serde_json::to_vec(d).ok()?.len() > 16384
        {
            return None;
        }
        let input = &d["input"];
        let window = &d["window"];
        let target = &d["target"];
        let view = &d["view_id"];
        let text = d["include_text"].as_bool()?;
        let screenshot = d["include_screenshot"].as_bool()?;
        self.share = match (text, screenshot) {
            (true, true) => "Return window text, controls and a screenshot to the agent.",
            (false, true) => "Return a screenshot of this window to the agent.",
            (true, false) => "Return window text and controls to the agent.",
            (false, false) => "Return window information without text or screenshots.",
        };
        if action == "list_windows" {
            if !window.is_null() || !view.is_null() || !target.is_null() || text || screenshot {
                return None;
            }
            self.label = "List open windows";
            self.share = "Share matching app and window titles with the agent.";
            if exact(input, &["query"]) && visible(&input["query"], true) {
                self.rows.push(("Filter", input["query"].to_string()));
            } else if !exact(input, &[]) {
                return None;
            }
            return Some(());
        }
        if !exact(window, &["window_id", "title", "app", "hwnd", "pid"])
            || !visible(&window["window_id"], false)
            || !visible(&window["app"], false)
            || !visible(&window["title"], true)
            || window["pid"].as_u64()? == 0
            || window["hwnd"].as_u64()? == 0
        {
            return None;
        }
        self.rows.extend([
            ("Application", window["app"].to_string()),
            ("Window title", window["title"].to_string()),
            ("Window ID", window["window_id"].to_string()),
            (
                "Process and window",
                format!("PID {} · handle {}", window["pid"], window["hwnd"]),
            ),
        ]);
        if matches!(action, "focus" | "observe") {
            if !target.is_null() || !view.is_null() || !exact(input, &[]) {
                return None;
            }
            self.label = if action == "focus" {
                "Bring window to front"
            } else {
                "Inspect window"
            };
            return Some(());
        }
        if !visible(view, false) {
            return None;
        }
        self.rows.push(("View", view.to_string()));
        if !target.is_null() {
            if !matches!(action, "click" | "set_value")
                || !exact(target, &["ref", "role", "name"])
                || !visible(&target["ref"], false)
                || !visible(&target["role"], true)
                || !visible(&target["name"], true)
            {
                return None;
            }
            if ["password", "securetextfield", "passcode", "one-time code"]
                .iter()
                .any(|k| {
                    ["name", "role"].iter().any(|field| {
                        target[field]
                            .as_str()
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                            .contains(k)
                    })
                })
            {
                return None;
            }
            self.rows.extend([
                ("Control", target["name"].to_string()),
                ("Role", target["role"].to_string()),
                ("Reference", target["ref"].to_string()),
            ]);
        }
        self.label = match action {
            "type_text" if exact(input, &["text"]) && visible(&input["text"], false) => {
                self.rows.push(("Text", input["text"].to_string()));
                "Type into focused control"
            }
            "set_value"
                if !target.is_null()
                    && exact(input, &["value"])
                    && visible(&input["value"], true) =>
            {
                self.rows.push(("New value", input["value"].to_string()));
                if input["value"] == "" {
                    "Clear control"
                } else {
                    "Replace control value"
                }
            }
            "press_key" if exact(input, &["keys"]) => {
                let keys = &input["keys"];
                if !(visible(keys, false)
                    && keys.as_str()?.len() <= 128
                    && !keys.as_str()?.contains(char::is_whitespace)
                    || keys.as_array().is_some_and(|v| {
                        (1..=16).contains(&v.len())
                            && v.iter().all(|k| {
                                visible(k, false)
                                    && k.as_str().is_some_and(|s| {
                                        s.len() <= 32 && !s.contains(char::is_whitespace)
                                    })
                            })
                    }))
                {
                    return None;
                }
                self.rows.push(("Keys", keys.to_string()));
                "Press keys"
            }
            "scroll" if exact(input, &["x", "y", "delta"]) => {
                let delta = i32::try_from(input["delta"].as_i64()?).ok()?;
                if delta == 0 || delta == i32::MIN {
                    return None;
                }
                self.rows.push(("Point in view", point(input, "x", "y")?));
                self.rows.push(("Scroll amount", delta.to_string()));
                if delta < 0 {
                    "Scroll up"
                } else {
                    "Scroll down"
                }
            }
            "drag" if exact(input, &["from_x", "from_y", "to_x", "to_y"]) => {
                self.rows
                    .push(("From point in view", point(input, "from_x", "from_y")?));
                self.rows
                    .push(("To point in view", point(input, "to_x", "to_y")?));
                "Drag"
            }
            "click" if !target.is_null() && exact(input, &["action"]) => {
                match input["action"].as_str()? {
                    "invoke" => "Activate control",
                    "select" => "Select control",
                    "toggle" => "Toggle control",
                    "expand" => "Expand control",
                    "collapse" => "Collapse control",
                    "scroll_into_view" => "Scroll to control",
                    _ => return None,
                }
            }
            "click" => {
                if target.is_null() {
                    if !exact(input, &["x", "y", "button", "count"]) {
                        return None;
                    }
                    self.rows.push(("Point in view", point(input, "x", "y")?));
                } else if input
                    .as_object()?
                    .keys()
                    .any(|k| !matches!(k.as_str(), "button" | "count"))
                {
                    return None;
                }
                let button = match input.get("button") {
                    Some(v) => v.as_str()?,
                    None => "left",
                };
                let count = match input.get("count") {
                    Some(v) => v.as_u64()?,
                    None => 1,
                };
                if !matches!(button, "left" | "right" | "middle") || !matches!(count, 1 | 2) {
                    return None;
                }
                self.rows.push(("Button", button.into()));
                if count == 1 { "Click" } else { "Double-click" }
            }
            _ => return None,
        };
        Some(())
    }
}

impl Proposal for Operation {
    const CHANNEL: &'static str = "desktop";
    const UNKNOWN: &'static str =
        "Desktop approval wasn’t confirmed. Check the target app before trying again.";
    const INVALID: &'static str =
        "Declined a desktop action because its review was incomplete or unsafe to display.";
    fn generation(&self) -> u64 {
        self.generation
    }
    fn operation_id(&self) -> Option<&str> {
        Some(&self.id)
    }
    fn read(mut raw: Value, key: &Identity) -> Option<Self> {
        if !exact(
            &raw,
            &[
                "schema",
                "approval_id",
                "operation_id",
                "action",
                "chat_id",
                "run_id",
                "admission_id",
                "kernel_generation",
                "workspace_revision",
                "details",
                "complete",
                "preview_digest",
            ],
        ) || raw["schema"] != "variant1.desktop-review.v1"
            || raw["complete"] != true
            || raw["chat_id"] != key.chat
            || raw["run_id"] != key.run
            || raw["admission_id"] != key.admission
            || !hex(key.approval.strip_prefix("desktop_")?, 48)
            || !hex(raw["operation_id"].as_str()?, 32)
        {
            return None;
        }
        raw.as_object_mut()?.remove("preview_digest")?;
        raw.sort_all_objects();
        let bytes = serde_json::to_vec(&raw).ok()?;
        if bytes.len() > 24 * 1024 || sha256(&bytes) != key.digest {
            return None;
        }
        let mut op = Self {
            id: raw["operation_id"].as_str()?.into(),
            label: "",
            rows: vec![],
            share: "",
            generation: raw["kernel_generation"].as_u64().filter(|n| *n > 0)?,
            revision: raw["workspace_revision"].as_u64()?,
        };
        op.details(raw["action"].as_str()?, &raw["details"])?;
        Some(op)
    }
}

#[cfg(test)]
#[path = "computer_tests.rs"]
pub(crate) mod tests;
