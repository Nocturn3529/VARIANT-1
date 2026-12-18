use crate::review::sha256;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
use zeroize::Zeroizing;

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Transport {
    #[default]
    Local,
    Http,
    Sse,
}

impl Transport {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Local => "stdio",
            Self::Http => "streamable_http",
            Self::Sse => "sse",
        }
    }

    pub fn local(self) -> bool {
        self == Self::Local
    }
}

#[derive(Default)]
pub(super) struct Binding {
    pub name: String,
    pub prefix: &'static str,
}

#[derive(Default)]
pub(super) struct Form {
    pub server: String,
    pub transport: Transport,
    pub destination: String,
    pub arguments: String,
    pub bindings: Vec<Binding>,
}

pub(super) fn identifier(s: &str) -> bool {
    s.len() <= 512
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn literal(s: &str) -> bool {
    !s.is_empty() && s.len()<=8192 && s.trim()==s && !s.chars().any(|c| c.is_control() || matches!(c,
      '\u{ad}'|'\u{61c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}

fn endpoint(s: &str) -> bool {
    if s.contains(['\\', '?', '#', '@']) || s.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(url) = url::Url::parse(s) else {
        return false;
    };
    let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && (s.starts_with("https://") || (local && s.starts_with("http://")))
}

pub(super) struct Secret {
    pub key: String,
    pub name: String,
    pub prefix: &'static str,
    pub value: Zeroizing<String>,
}

pub(super) struct Plan {
    pub spec: Value,
    pub digest: String,
    pub secrets: Vec<Secret>,
}

impl Plan {
    pub fn filled(&self) -> bool {
        self.secrets.iter().all(|field| {
            let value = field.value.as_str();
            !value.trim().is_empty()
                && value.len() <= 8192
                && !value.chars().any(char::is_control)
                && (self.spec["transport"] == "stdio"
                    || value.bytes().all(|b| b.is_ascii_graphic()))
        })
    }

    pub fn attach(self, cmd: &mut Value) {
        cmd["spec"] = self.spec;
        cmd["approved_spec_digest"] = self.digest.into();
        if !self.secrets.is_empty() {
            let values = self
                .secrets
                .into_iter()
                .map(|mut field| (field.key, Value::String(std::mem::take(&mut *field.value))));
            cmd["credential_values"] = Value::Object(values.collect());
        }
    }
}

impl Form {
    pub fn plan(&self) -> Result<Plan, &'static str> {
        if !identifier(&self.server) {
            return Err("Enter a server ID starting with a letter or number.");
        }
        let mut spec = json!({"transport":self.transport.kind()});
        let dest = self.destination.as_str();
        if self.transport.local() {
            if !literal(dest) || !Path::new(dest).is_absolute() {
                return Err("Enter an absolute path to an executable.");
            }
            let mut command = vec![dest];
            for arg in self.arguments.lines() {
                if command.len() >= 256 || !literal(arg) {
                    return Err(
                        "Use one argument per line without blank lines or surrounding spaces.",
                    );
                }
                command.push(arg);
            }
            spec["command"] = json!(command);
        } else {
            if !literal(dest) || !endpoint(dest) {
                return Err(
                    "Enter an HTTPS endpoint without sign-in details, a query or a fragment. HTTP is allowed on loopback IP addresses.",
                );
            }
            spec["url"] = dest.into();
        }
        let target = if self.transport.local() {
            "env"
        } else {
            "headers"
        };
        let mut names = BTreeSet::new();
        let mut secrets = vec![];
        for (i, field) in self.bindings.iter().enumerate() {
            let name = field.name.as_str();
            if i >= 32
                || name.is_empty()
                || name.len() > 160
                || !name.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || b == b'_' || !self.transport.local() && b == b'-'
                })
                || !names.insert(name.to_ascii_lowercase())
                || !(field.prefix.is_empty()
                    || !self.transport.local()
                        && matches!(field.prefix, "Bearer " | "Basic " | "Token "))
            {
                return Err("Check the credential names. Each field must have a unique name.");
            }
            let key = format!("field-{}", i + 1);
            spec["credential_refs"][target][name] = if field.prefix.is_empty() {
                json!(key)
            } else {
                json!({"reference":key,"prefix":field.prefix})
            };
            secrets.push(Secret {
                key,
                name: name.into(),
                prefix: field.prefix,
                value: Zeroizing::default(),
            });
        }
        spec.sort_all_objects();
        let bytes = serde_json::to_vec(&spec).map_err(|_| "Check the connection details.")?;
        if bytes.len() > 128 * 1024 {
            return Err("The server configuration is too large.");
        }
        let digest = sha256(&bytes);
        Ok(Plan {
            spec,
            digest,
            secrets,
        })
    }
}
