use super::Action;
use serde::Deserialize;
use std::net::IpAddr;
use url::Url;

pub const PROTOCOL: &str = "openai.chat_completions";

fn destination(base: &str) -> bool {
    if base.len() > 2000 || base.ends_with('/') {
        return false;
    }
    let Ok(url) = Url::parse(base) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let valid_host = match (url.scheme(), ip) {
        ("http", Some(addr)) => addr.is_loopback(),
        ("https", Some(_)) => true,
        ("https", None) => {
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
        }
        _ => false,
    };
    valid_host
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

pub(super) fn valid_id(value: &str) -> bool {
    value.starts_with("custom-")
        && (8..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

pub(super) fn visible(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(|c|
        c.is_control() || matches!(c, '\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Draft {
    pub name: String,
    pub provider_id: String,
    pub discover: bool,
    pub make_default: bool,
    pub base: String,
    pub model: String,
    pub context: String,
}

impl Draft {
    pub fn tokens(&self) -> Option<u64> {
        if self.context.is_empty() {
            return Some(0);
        }
        if self.context.len() > 10 || !self.context.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value = self.context.parse::<u64>().ok()?;
        (value == 0 || (1024..=2_147_483_647).contains(&value)).then_some(value)
    }

    pub fn can_test(&self) -> bool {
        visible(&self.name) && self.name.chars().count() <= 120 && destination(&self.base)
    }
    pub fn problem(&self) -> Option<&'static str> {
        if !visible(&self.name) || self.name.chars().count() > 120 {
            Some("Enter a name of up to 120 characters with no surrounding spaces.")
        } else if !self.provider_id.is_empty() && !valid_id(&self.provider_id) {
            Some(
                "Use custom- followed by lowercase letters, numbers, dots, underscores or dashes, up to 80 characters.",
            )
        } else if !destination(&self.base) {
            Some(
                "Use an exact HTTPS address or a local HTTP loopback IP. Leave out credentials, queries and the final slash.",
            )
        } else if !(1..=300).contains(&self.model.len())
            || !self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
        {
            Some("Enter a model ID with up to 300 letters, digits or . _ : / @ + - characters.")
        } else if self.tokens().is_none() {
            Some("Leave the context window blank or enter 1,024 to 2,147,483,647 tokens.")
        } else {
            None
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Endpoint {
    pub id: String,
    name: String,
    pub base_url: String,
    model: String,
    pub models: Vec<String>,
    context_length: u64,
    pub discover_models: bool,
    #[serde(default)]
    guarded_discovery: bool,
    #[serde(default)]
    can_activate: bool,
    pub is_current: bool,
    has_api_key: bool,
    pub credential_count: u64,
    pub in_use: bool,
    editable: bool,
    can_remove: bool,
    can_replace_key: bool,
    pub protocol: String,
}

impl Endpoint {
    pub fn can_discover(&self, storage: bool) -> bool {
        self.guarded_discovery
            && self.protocol == PROTOCOL
            && self.displayable()
            && match self.credential_count {
                0 => !self.has_api_key && self.base_url.starts_with("http://"),
                1 => self.has_api_key && storage && self.can_replace_key,
                _ => false,
            }
    }

    pub fn draft(&self) -> Draft {
        Draft {
            name: self.name.clone(),
            provider_id: self.id.clone(),
            discover: self.discover_models,
            make_default: false,
            base: self.base_url.clone(),
            model: self.model.clone(),
            context: if self.context_length == 0 {
                String::new()
            } else {
                self.context_length.to_string()
            },
        }
    }

    pub fn displayable(&self) -> bool {
        valid_id(&self.id)
            && self.draft().problem().is_none()
            && matches!(self.protocol.as_str(), PROTOCOL | "other")
            && self.models.len() <= 500
            && self
                .models
                .iter()
                .all(|s| s.chars().count() <= 300 && visible(s))
    }

    pub fn allows(&self, action: Action, storage: bool) -> bool {
        if self.protocol != PROTOCOL
            || self.credential_count > 1
            || self.has_api_key != (self.credential_count == 1)
            || !self.displayable()
        {
            return false;
        }
        match action {
            Action::Create => false,
            Action::Activate => {
                self.can_activate && !self.is_current && (!self.has_api_key || storage)
            }
            Action::Edit => self.editable && !self.in_use && !self.is_current,
            Action::Remove => {
                self.can_remove
                    && self.editable
                    && !self.in_use
                    && !self.is_current
                    && !self.has_api_key
            }
            Action::SetKey => storage && self.can_replace_key,
            Action::ClearKey => storage && self.can_replace_key && self.has_api_key,
        }
    }

    pub fn changed(&self, draft: &Draft) -> bool {
        self.base_url == draft.base
            && self.id == draft.provider_id
            && (self.discover_models != draft.discover
                || self.model != draft.model
                || self.name != draft.name
                || Some(self.context_length) != draft.tokens())
    }
}
