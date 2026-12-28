use super::{Action, Deck, Instant, Preferences, Query, Scope, Target, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;

pub(crate) const ENGINES: [&str; 5] = [
    "Google Chrome",
    "Google Chrome for Testing",
    "Chromium",
    "Microsoft Edge",
    "Brave Browser",
];
const PROVIDERS: [&str; 3] = ["browserbase", "browser-use", "firecrawl"];
pub(crate) const TIMEOUTS: [(&str, &str, u64); 3] = [
    ("command_timeout_s", "Command", 10),
    ("click_timeout_s", "Click", 4),
    ("navigation_timeout_s", "Navigation", 30),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub(crate) enum Mode {
    #[default]
    Managed,
    Personal,
    Cdp,
    Cloud,
}

impl Mode {
    pub(crate) const ALL: [Self; 4] = [Self::Managed, Self::Personal, Self::Cdp, Self::Cloud];

    fn id(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Personal => "personal",
            Self::Cdp => "cdp",
            Self::Cloud => "cloud",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Managed => "Managed browser",
            Self::Personal => "Personal profile copy",
            Self::Cdp => "Existing browser (CDP)",
            Self::Cloud => "Cloud browser",
        }
    }
}

pub(super) fn digest(value: &Value) -> String {
    let fields = value
        .as_object()
        .unwrap()
        .iter()
        .collect::<BTreeMap<_, _>>();
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(serde_json::to_vec(&fields).unwrap()) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

pub(super) fn public(value: &Value) -> Value {
    let mut result = json!({"mode":value["mode"]});
    for key in [
        "headed",
        "record_sessions",
        "allow_private_urls",
        "evaluate_enabled",
    ] {
        if let Some(flag) = value[key].as_bool() {
            result[key] = flag.into();
        }
    }
    result
}

fn identifier(id: &str, limit: usize) -> bool {
    let lower = id.to_ascii_lowercase();
    (1..=limit).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-"]
            .iter()
            .any(|p| lower.starts_with(p))
        && !matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        && !matches!(
            lower.as_bytes(),
            [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
        )
}

fn loopback(raw: &str) -> bool {
    if raw.len() > 4096
        || !raw.is_ascii()
        || raw.contains(['@', '%', '?', '#', '\\'])
        || raw
            .bytes()
            .any(|c| c.is_ascii_whitespace() || c.is_ascii_control())
    {
        return false;
    }
    let Some((scheme, tail)) = raw.split_once("://") else {
        return false;
    };
    let authority = tail.split('/').next().unwrap_or_default();
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    let Some(name) = url.host_str() else {
        return false;
    };
    let canonical = name.trim_end_matches('.').trim_matches(['[', ']']);
    !authority.is_empty()
        && !authority.ends_with(':')
        && !name.ends_with("..")
        && scheme.eq_ignore_ascii_case(url.scheme())
        && matches!(url.scheme(), "ws" | "wss" | "http" | "https")
        && url.port_or_known_default().is_some_and(|n| n > 0)
        && (canonical == "localhost"
            || canonical
                .parse::<std::net::IpAddr>()
                .is_ok_and(|a| a.to_canonical().is_loopback()))
        && url
            .path()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'~'))
}

fn valid_copy(value: &Value) -> bool {
    value["mode"] == "personal"
        && ["browser_id", "profile_id"]
            .iter()
            .all(|key| value[*key].as_str().is_some_and(|id| identifier(id, 128)))
        && value.as_object().is_some_and(|map| {
            map.iter().all(|(key, v)| match key.as_str() {
                "mode" | "browser_id" | "profile_id" => true,
                "headed" | "record_sessions" | "allow_private_urls" | "evaluate_enabled" => {
                    v.is_boolean()
                }
                "command_timeout_s" | "click_timeout_s" | "navigation_timeout_s" => {
                    v.as_u64().is_some_and(|n| (1..=300).contains(&n))
                }
                "dialog_policy" => v == "auto_accept" || v == "auto_dismiss",
                _ => false,
            })
        })
}

#[derive(Clone, Default)]
pub(crate) struct Draft {
    pub mode: Mode,
    pub endpoint: String,
    pub provider: &'static str,
    pub project: String,
    pub profile: Option<usize>,
    pub engine: Option<&'static str>,
    pub headed: bool,
    pub recording: bool,
    pub accept: bool,
    pub private: bool,
    pub seconds: [u64; 3],
}

pub(crate) struct Editor {
    pub edit_id: uuid::Uuid,
    pub open: bool,
    pub review: Option<Value>,
    pub draft: Draft,
    pub providers: Vec<&'static str>,
    pub copies: Vec<Value>,
    pub copies_verified: bool,
    pub headed: bool,
    pub headless: bool,
    pub local_only: bool,
    pub custom_saved: bool,
    saved: Draft,
    scope: String,
    revision: i64,
    catalog: Value,
}

impl Editor {
    pub(super) fn read(msg: &Value, chat: &str) -> Option<Box<Self>> {
        let caps = &msg["catalog"];
        let opts = &msg["options"];
        if opts["version"] != 1
            || chat.is_empty()
            || opts["chat_id"] != chat
            || caps["external_confirmation_required"] != true
            || caps["managed_only"] == true
            || caps["agent_evaluation"] != false
        {
            return None;
        }
        let scope = opts["scope"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let revision = opts["revision"].as_i64().filter(|r| *r >= 0)?;
        let profiles = opts["copies"].as_array()?;
        if profiles.len() > 32 || !profiles.iter().all(valid_copy) {
            return None;
        }
        let copies_verified = opts["copies_verified"].as_bool()?;
        let providers: Vec<_> = PROVIDERS
            .into_iter()
            .filter(|name| {
                caps["cloud_providers"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row["id"] == *name && row["credential_service"] == "browser")
                })
            })
            .collect();
        let headed = caps["headed_available"].as_bool()?;
        let headless = caps["headless_available"].as_bool()?;
        let local_only = caps["local_only"].as_bool()?;
        let saved = &opts["saved"];
        let mode = Mode::ALL
            .into_iter()
            .find(|m| saved["mode"] == m.id())
            .unwrap_or_default();
        let draft = Draft {
            mode,
            headed: saved["headed"].as_bool().unwrap_or(headed),
            recording: saved["record_sessions"] == true,
            accept: saved["dialog_policy"] == "auto_accept",
            private: local_only || saved["allow_private_urls"] == true,
            seconds: TIMEOUTS.map(|(key, _, default)| {
                saved[key]
                    .as_u64()
                    .filter(|n| (1..=300).contains(n))
                    .unwrap_or(default)
            }),
            provider: providers
                .iter()
                .copied()
                .find(|v| saved["cloud_provider"] == *v)
                .unwrap_or_default(),
            ..Draft::default()
        };
        Some(Box::new(Self {
            edit_id: uuid::Uuid::new_v4(),
            draft: draft.clone(),
            saved: draft,
            review: None,
            open: false,
            custom_saved: saved["custom_executable"] == true,
            providers,
            copies_verified,
            copies: profiles.clone(),
            headed,
            headless,
            local_only,
            revision,
            scope: scope.to_owned(),
            catalog: caps.clone(),
        }))
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.review = None;
        self.draft = self.saved.clone();
    }

    pub(crate) fn reset(&mut self) {
        self.close();
        self.edit_id = uuid::Uuid::new_v4();
        self.open = true;
    }

    pub(crate) fn field(&self, key: &str, mode: Mode) -> bool {
        self.catalog["fields"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["key"] == key
                    && row["modes"]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|v| v == mode.id()))
            })
        })
    }

    pub(crate) fn supports(&self, mode: Mode) -> bool {
        self.catalog["modes"]
            .as_array()
            .is_some_and(|modes| modes.iter().any(|v| v == mode.id()))
            && TIMEOUTS.iter().all(|(key, _, _)| self.field(key, mode))
            && self.field("dialog_policy", mode)
            && self.field("allow_private_urls", mode)
            && match mode {
                Mode::Managed => (self.headed || self.headless) && self.field("headed", mode),
                Mode::Personal => self.copies_verified && !self.copies.is_empty(),
                Mode::Cdp => self.field("cdp_url", mode),
                Mode::Cloud => {
                    !self.local_only
                        && !self.providers.is_empty()
                        && self.field("cloud_provider", mode)
                }
            }
    }

    pub(crate) fn selection(&self) -> Result<Value, &'static str> {
        let d = &self.draft;
        if !self.supports(d.mode) {
            return Err("Choose a browser available in this launch.");
        }
        if d.mode == Mode::Personal {
            let copy = d
                .profile
                .and_then(|i| self.copies.get(i))
                .ok_or("Select a verified copy for this chat.")?;
            if copy["record_sessions"] == true && !self.field("record_sessions", d.mode)
                || (if copy["headed"] == false {
                    !self.headless
                } else {
                    !self.headed
                })
            {
                return Err("The browser or recorder required by this copy is unavailable.");
            }
            return Ok(copy.clone());
        }
        let mut value = json!({"mode":d.mode.id(),"dialog_policy":if d.accept {"auto_accept"} else {"auto_dismiss"},
            "allow_private_urls": d.private, "evaluate_enabled":false});
        for ((key, _, _), seconds) in TIMEOUTS.iter().zip(d.seconds) {
            if !(1..=300).contains(&seconds) {
                return Err("Timeouts must be between 1 and 300 seconds.");
            }
            value[*key] = seconds.into();
        }
        match d.mode {
            Mode::Managed => {
                if let Some(name) = d.engine {
                    if !ENGINES.contains(&name) || !self.field("executable_path", d.mode) {
                        return Err("Choose a supported browser executable.");
                    }
                    value["executable_path"] =
                        json!(format!("/Applications/{name}.app/Contents/MacOS/{name}"));
                } else if (d.headed && !self.headed) || (!d.headed && !self.headless) {
                    return Err("The selected window mode isn’t installed.");
                }
                if d.recording && !self.field("record_sessions", d.mode) {
                    return Err("Recording is unavailable. Turn it off to continue.");
                }
                value["headed"] = d.headed.into();
                value["record_sessions"] = d.recording.into();
            }
            Mode::Cdp => {
                if !loopback(&d.endpoint) {
                    return Err(
                        "Enter a loopback HTTP(S) or WS(S) address without credentials, query or fragment.",
                    );
                }
                value["cdp_url"] = json!(d.endpoint);
            }
            Mode::Cloud => {
                if !self.providers.contains(&d.provider) {
                    return Err("Choose a supported cloud provider.");
                }
                value["cloud_provider"] = d.provider.into();
                if d.provider == "browserbase" {
                    if !self.field("project_id", d.mode) || !identifier(&d.project, 200) {
                        return Err("Enter a valid Browserbase project ID, never an API key.");
                    }
                    value["project_id"] = json!(d.project);
                }
            }
            Mode::Personal => unreachable!(),
        }
        Ok(value)
    }
}

impl Preferences {
    pub(crate) fn can_configure(&self, deck: &Deck) -> bool {
        self.trace.is_none()
            && !self.busy()
            && self.epoch == deck.epoch
            && self.chat == deck.active
            && !self.chat.is_empty()
            && deck.ready()
            && deck.switching.is_none()
            && self
                .current
                .as_ref()
                .zip(self.options.as_ref())
                .is_some_and(|(s, e)| s.selection.revision == e.revision)
            && match self.prompt() {
                Some(Action::Choose) => true,
                None => {
                    deck.current()
                        .is_some_and(|c| c.pending.is_none() && c.controls_idle())
                        && deck.recovery.status().is_none()
                        && !deck.questions.pending(&deck.active)
                }
                _ => false,
            }
    }

    pub(crate) fn waiting_options(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !deck.ready()
            || self.prompt() != Some(Action::Choose)
            || self.busy()
            || self.trace.is_some()
        {
            return None;
        }
        Some(self.request(Query::Settings, now))
    }

    pub(crate) fn confirm_options(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !self.can_configure(deck) {
            return None;
        }
        let editor = self.options.as_mut()?;
        let checked = editor.review.take()?;
        if !editor.open || editor.selection().ok()? != checked {
            return None;
        }
        let query = Query::Save(
            Scope::Chat,
            editor.revision,
            Target::Configured(checked, editor.scope.clone()),
        );
        Some(self.request(query, now))
    }
}
