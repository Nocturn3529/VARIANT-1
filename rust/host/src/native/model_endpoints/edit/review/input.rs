use super::{form, Draft, Problem, BAD_FORM};
use anyhow::{ensure, Context, Result};
use reqwest::Url;
use serde_json::Value;
use std::net::IpAddr;
use zeroize::Zeroizing;

pub(super) fn destination(base: &str) -> bool {
    let Ok(url) = Url::parse(base) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let dns = || {
        host.len() <= 253
            && host.contains('.')
            && host
                .rsplit('.')
                .next()
                .is_some_and(|t| t.bytes().any(|b| b.is_ascii_alphabetic()))
            && host.split('.').all(|s| {
                (1..=63).contains(&s.len())
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
    };
    (match url.scheme() {
        "https" => ip.is_some() || dns(),
        "http" => ip.is_some_and(|a| a.is_loopback()),
        _ => false,
    }) && base.len() <= 2000
        && !base.ends_with('/')
        && url.as_str().trim_end_matches('/') == base
        && url.port() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.path() == "/"
            || url.path()[1..].split('/').all(|s| {
                !matches!(s, "" | "." | "..")
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            }))
}

pub(super) fn visible(value: &str) -> bool {
    !value.is_empty() && value.trim()==value && !value.chars().any(|c|
        c.is_control() || matches!(c, '\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

pub(super) fn model(value: &str) -> bool {
    (1..=300).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

pub(super) enum Change {
    Draft(Draft, bool),
    Activate,
    Remove,
    Set(Zeroizing<String>),
    Clear,
}

pub(super) struct Submission {
    pub action: String,
    pub revision: String,
    pub id: String,
    pub base: String,
    pub change: Change,
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| visible(s))
        .context(Problem(BAD_FORM))
}

pub(super) fn parse(v: &Value) -> Result<Submission> {
    let n = v.as_object().context(Problem(BAD_FORM))?.len();
    let revision = text(v, "expected_revision")?;
    ensure!(
        v["approved"] == true
            && revision.len() == 64
            && revision.bytes().all(|c| c.is_ascii_hexdigit()),
        Problem(BAD_FORM)
    );
    let action = text(v, "action")?;
    let new = matches!(action, "create" | "create_default");
    let row = if matches!(
        action,
        "edit" | "create" | "create_default" | "edit_default"
    ) {
        &v["endpoint"]
    } else {
        v
    };
    let id = if new { "" } else { text(row, "id")? };
    let base = text(row, "base_url")?;
    ensure!(
        (new || form::id(id)) && destination(base),
        Problem(BAD_FORM)
    );
    let change = match action {
        "create" | "edit" | "create_default" | "edit_default" => {
            ensure!(
                n == 6 + usize::from(v.get("options").is_some())
                    && row
                        .as_object()
                        .is_some_and(|obj| obj.len() == if new { 4 } else { 5 })
                    && text(row, "name")?.chars().count() <= 120
                    && model(text(row, "model")?)
                    && row["context_length"].as_u64().is_some(),
                Problem(BAD_FORM)
            );
            let mut draft = Draft::parse(row, false)?;
            draft.activate = action.ends_with("_default");
            ensure!(
                !draft.activate || v.get("options").is_some(),
                Problem(BAD_FORM)
            );
            let mut fixed = false;
            if let Some(options) = v.get("options") {
                ensure!(
                    options
                        .as_object()
                        .is_some_and(|obj| obj.len() == if new { 2 } else { 1 })
                        && options["discover_models"].is_boolean(),
                    Problem(BAD_FORM)
                );
                draft.row["discover_models"] = options["discover_models"].clone();
                if new {
                    let requested = options["provider_id"].as_str().context(Problem(BAD_FORM))?;
                    if !requested.is_empty() {
                        ensure!(form::id(requested), Problem(BAD_FORM));
                        draft.row["id"] = requested.into();
                        fixed = true;
                    }
                }
            } else if new {
                draft.row["discover_models"] = false.into();
            } else {
                draft.row.as_object_mut().unwrap().remove("discover_models");
            }
            Change::Draft(draft, fixed)
        }
        "activate" if n == 7 => Change::Activate,
        "remove" if n == 7 => Change::Remove,
        "clear_key" if n == 7 => Change::Clear,
        "set_key" if n == 8 => {
            let key = text(v, "key")?;
            ensure!(
                key.len() <= 16384
                    && key.bytes().all(|c| c.is_ascii_graphic() && c != b',')
                    && !id.contains(key)
                    && !base.contains(key),
                Problem(BAD_FORM)
            );
            Change::Set(Zeroizing::new(key.to_owned()))
        }
        _ => anyhow::bail!(Problem(BAD_FORM)),
    };
    Ok(Submission {
        action: action.into(),
        revision: revision.into(),
        id: id.into(),
        base: base.into(),
        change,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_are_exact_and_passive() {
        for input in [
            "https://api.example.org",
            "https://127.0.0.1:3456/v1",
            "http://[::1]:9090/api",
            "http://127.2.3.4:7777/v1",
            "https://abc.x-y.org/part.1/~v_2-",
        ] {
            assert!(destination(input), "{input}");
        }
        for input in [
            "http://api.example.org",
            "http://localhost:4545",
            "http://127.1",
            "http://2130706433",
            "https://host",
            "https://bad-.example",
            "https://host.test:443",
            "https://host.test:0",
            "https://host.test/",
            "https://host.test/a//b",
            "https://host.test/a%20b",
            "https://HOST.test",
            "https://host.test/a/../b",
            "https://host.test/key?query",
            "https://user@host.test",
            "https://host.test/#frag",
        ] {
            assert!(!destination(input), "{input}");
        }
    }
}
