// Only these dormant built-in adapters have reviewed native setup operations.
// Never turn arbitrary plugin controls, URLs or values into desktop actions.
use super::snapshot::visible;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Token,
    Users,
    Prefix,
    Mentions,
    Poll,
}

#[derive(Serialize, Deserialize)]
pub struct Field {
    pub kind: Kind,
    pub label: String,
    pub placeholder: String,
    pub advanced: bool,
    pub required: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Schema {
    pub fields: Vec<Field>,
    guide: bool,
}

impl Schema {
    pub fn guide(&self, adapter: &str) -> Option<&'static str> {
        self.guide.then(|| guide(adapter)).flatten()
    }

    pub fn get(&self, kind: Kind) -> Option<&Field> {
        self.fields.iter().find(|f| f.kind == kind)
    }
}

fn guide(adapter: &str) -> Option<&'static str> {
    match adapter {
        "telegram" => Some("https://t.me/BotFather"),
        "discord" => Some("https://discord.com/developers/applications"),
        _ => None,
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| s.len() <= 100 && s.trim() == *s && s.chars().all(visible))
        .map(str::to_owned)
}

pub(crate) fn project(row: &Value) -> Option<Value> {
    let adapter = row["id"].as_str()?;
    let url = guide(adapter)?;
    if row["builtin"] != true || row["extension"] == true {
        return None;
    }
    let prefix = if adapter == "telegram" {
        "TELEGRAM_"
    } else {
        "DISCORD_"
    };
    let mut fields = Vec::new();
    let mut seen = HashSet::new();
    let specs = row["fields"].as_array()?;
    if specs.len() > 12 {
        return None;
    }
    for spec in specs {
        let key = spec["key"].as_str()?.strip_prefix(prefix)?;
        let (kind, column, ty) = match key {
            "BOT_TOKEN" => (Kind::Token, "", "string"),
            "ALLOWED_USERS" => (Kind::Users, "allowed_users", "list"),
            "PREFIX" => (Kind::Prefix, "prefix", "string"),
            "MENTION_ONLY" if adapter == "discord" => (Kind::Mentions, "mention_only", "boolean"),
            "POLL_TIMEOUT" if adapter == "telegram" => (Kind::Poll, "poll_timeout", "integer"),
            _ => continue,
        };
        let label = text(&spec["label"])?;
        if !seen.insert(kind)
            || label.is_empty()
            || spec["config_key"] != column
            || spec["value_type"] != ty
            || spec["secret"].as_bool()? != (kind == Kind::Token)
        {
            return None;
        }
        fields.push(Field {
            kind,
            label,
            placeholder: text(&spec["placeholder"])?,
            required: spec["required"].as_bool()?,
            advanced: spec["advanced"].as_bool()?,
        });
    }
    if ![Kind::Token, Kind::Users, Kind::Prefix]
        .iter()
        .all(|k| seen.contains(k))
        || (adapter == "discord" && !seen.contains(&Kind::Mentions))
    {
        return None;
    }
    serde_json::to_value(Schema {
        fields,
        guide: row["docs_url"] == url,
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn direct_setup_keeps_only_supported_controls_and_exact_platform_links() {
        for id in ["telegram", "discord"] {
            let prefix = id.to_ascii_uppercase();
            let spec = |key: &str, column: &str, ty: &str, secret: bool| {
                json!({"key":format!("{prefix}_{key}"),"label":key,"value_type":ty,"config_key":column,
                    "advanced":!secret,"required":secret,"secret":secret,"placeholder":"","value":"discard me"})
            };
            let mut row = json!({"id":id,"builtin":true,"docs_url":guide(id),"values":{"field":"discard me"},
                "fields":[spec("BOT_TOKEN","","string",true),spec("ALLOWED_USERS","allowed_users","list",false),
                    spec("PREFIX","prefix","string",false),if id=="telegram"{spec("POLL_TIMEOUT","poll_timeout","integer",false)}
                        else {spec("MENTION_ONLY","mention_only","boolean",false)}]});
            let data = project(&row).unwrap();
            assert!(!data.to_string().contains("discard me"));
            let schema: Schema = serde_json::from_value(data).unwrap();
            assert_eq!(schema.guide(id), guide(id));
            assert_eq!(schema.fields.len(), 4);
            assert_eq!(schema.get(Kind::Poll).is_some(), id == "telegram");
            assert_eq!(schema.get(Kind::Mentions).is_some(), id == "discord");
            row["docs_url"] = "https://example.invalid/?token=discard".into();
            let safe: Schema = serde_json::from_value(project(&row).unwrap()).unwrap();
            assert!(safe.guide(id).is_none());
            row["extension"] = true.into();
            assert!(project(&row).is_none());
            row["extension"] = false.into();
            row["fields"][0]["secret"] = false.into();
            assert!(project(&row).is_none());
        }
    }
}
