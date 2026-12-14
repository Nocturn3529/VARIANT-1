use super::WORKSPACE_LIST;
use anyhow::{anyhow, ensure, Result};
use reqwest::{header, Client, StatusCode};
use serde::{
    de::{value::MapAccessDeserializer, Error, IgnoredAny, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Value};
use std::{collections::HashSet, fmt, time::Duration};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const FAILED: &str = "Could not verify OpenCode Go workspace models.";
const INVALID: &str = "Invalid OpenCode Go workspace model list.";
const EMPTY: &str = "This workspace has no usable OpenCode Go coding models.";
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_MODELS: usize = 500;
const MAX_CONTEXT: u64 = 2_147_483_647;
const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn identifier(id: &str) -> bool {
    id.len() <= 300
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && variant1_runtime::display::text(&id.into(), id.len(), false) == id
}

fn reasoning(raw: &Value) -> Option<Value> {
    let supported = raw["supported"].as_bool()?;
    let mut result = json!({"supported":supported});
    if !supported {
        return Some(result);
    }
    if let Some(offered) = raw["effort"].as_array() {
        let levels: Vec<_> = EFFORTS
            .into_iter()
            .filter(|level| offered.iter().any(|v| v.as_str() == Some(*level)))
            .collect();
        result["effort"] = json!(levels);
    }
    if raw["toggle"] == true {
        result["toggle"] = Value::Bool(true);
    }
    let default = &raw["default"];
    let value = &default["value"];
    if default["type"] == "effort"
        && result["effort"]
            .as_array()
            .is_some_and(|list| list.contains(value))
    {
        result["default"] = json!({"type":"effort","value":value});
    } else if raw["toggle"] == true && value.is_boolean() {
        result["default"] = json!({"type":"toggle","value":value});
    }
    Some(result)
}

pub(super) fn valid(rows: &Value) -> bool {
    let Some(rows) = rows
        .as_array()
        .filter(|rows| (1..=MAX_MODELS).contains(&rows.len()))
    else {
        return false;
    };
    let mut seen = HashSet::new();
    rows.iter().all(|row| {
        row["id"]
            .as_str()
            .is_some_and(|id| identifier(id) && seen.insert(id))
            && row.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .all(|key| matches!(key.as_str(), "id" | "context_length" | "reasoning"))
            })
            && row
                .get("context_length")
                .is_none_or(|v| matches!(v.as_u64(), Some(1..=MAX_CONTEXT)))
            && row
                .get("reasoning")
                .is_none_or(|v| reasoning(v).as_ref() == Some(v))
    })
}

fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    de.deserialize_map(Object::<T>(std::marker::PhantomData))
}

#[derive(Deserialize)]
struct Listing {
    #[serde(rename = "opencode-go", deserialize_with = "object")]
    go: Provider,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Provider {
    #[serde(deserialize_with = "entries")]
    models: Vec<Value>,
    error: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
struct Capabilities {
    #[serde(default, deserialize_with = "object")]
    tools: Tools,
    reasoning: Option<Value>,
}

#[derive(Default, Deserialize)]
struct Tools {
    supported: Option<bool>,
}

#[derive(Default, Deserialize)]
struct Modalities {
    output: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Limit {
    Tokens { context: u64 },
    Other(IgnoredAny),
}

fn chat() -> String {
    "chat".into()
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Model {
    Chat {
        #[serde(rename = "type", default = "chat")]
        kind: String,
        #[serde(default, deserialize_with = "object")]
        capabilities: Capabilities,
        #[serde(default, deserialize_with = "object")]
        modalities: Modalities,
        limit: Option<Limit>,
        error: Option<IgnoredAny>,
        #[serde(rename = "$serde_json::private::Number")]
        number: Option<IgnoredAny>,
    },
    Other(IgnoredAny),
}

impl Model {
    fn project(self, id: &str) -> Option<Value> {
        let Self::Chat {
            kind,
            capabilities,
            modalities,
            limit,
            error: None,
            number: None,
        } = self
        else {
            return None;
        };
        if kind != "chat"
            || capabilities.tools.supported == Some(false)
            || modalities.output.is_some_and(|out| {
                !out.is_empty()
                    && (!out.iter().any(|v| v == "text") || out.iter().any(|v| v == "audio"))
            })
        {
            return None;
        }
        let mut row = json!({"id":id});
        if let Some(Limit::Tokens {
            context: tokens @ 1..=MAX_CONTEXT,
        }) = limit
        {
            row["context_length"] = json!(tokens);
        }
        if let Some(rule) = capabilities.reasoning.as_ref().and_then(reasoning) {
            row["reasoning"] = rule;
        }
        Some(row)
    }
}

fn entries<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<Value>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Vec<Value>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded OpenCode Go model map")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut seen = HashSet::new();
            let mut rows = Vec::new();
            let mut count = 0;
            while let Some(id) = map.next_key::<String>()? {
                count += 1;
                if count > 4096 {
                    return Err(A::Error::custom(INVALID));
                }
                if !identifier(&id) {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                if !seen.insert(id.clone()) {
                    return Err(A::Error::custom(INVALID));
                }
                if let Some(row) = map.next_value::<Model>()?.project(&id) {
                    if rows.len() == MAX_MODELS {
                        return Err(A::Error::custom(INVALID));
                    }
                    rows.push(row);
                }
            }
            Ok(rows)
        }
    }
    de.deserialize_map(Entries)
}

pub(super) fn parse(data: &[u8]) -> Result<Vec<Value>> {
    ensure!(
        data.len() <= MAX_BYTES && data.trim_ascii_start().starts_with(b"{"),
        INVALID
    );
    let listing: Listing = serde_json::from_slice(data).map_err(|_| anyhow!(INVALID))?;
    ensure!(
        listing.error.is_none() && listing.go.error.is_none(),
        INVALID
    );
    ensure!(!listing.go.models.is_empty(), EMPTY);
    Ok(listing.go.models)
}

#[derive(Default)]
struct Console {
    #[cfg(test)]
    local: Option<std::net::SocketAddr>,
}

impl Console {
    async fn fetch(self, access: &str) -> Result<Vec<Value>> {
        ensure!(
            (1..=32 * 1024).contains(&access.len()) && access.bytes().all(|b| b.is_ascii_graphic()),
            FAILED
        );
        let bearer = Zeroizing::new(format!("Bearer {access}"));
        let mut auth = header::HeaderValue::from_str(&bearer).map_err(|_| anyhow!(FAILED))?;
        auth.set_sensitive(true);
        let url = WORKSPACE_LIST;
        #[cfg(test)]
        let url = match self.local {
            Some(addr) => {
                ensure!(addr.ip().is_loopback() && addr.port() != 0, FAILED);
                format!("http://{addr}/console/api/v1/models")
            }
            None => url.to_owned(),
        };
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| anyhow!(FAILED))?;
        let mut response = client
            .get(url)
            .header(header::USER_AGENT, "VARIANT-1")
            .header(header::AUTHORIZATION, auth)
            .send()
            .await
            .map_err(|_| anyhow!(FAILED))?;
        ensure!(response.status() == StatusCode::OK, FAILED);
        ensure!(
            response
                .content_length()
                .is_none_or(|n| n <= MAX_BYTES as u64),
            INVALID
        );
        let mut body = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| anyhow!(FAILED))? {
            ensure!(chunk.len() <= MAX_BYTES - body.len(), INVALID);
            body.extend_from_slice(&chunk);
        }
        let rows = parse(&body)?;
        ensure!(
            rows.iter()
                .all(|row| row["id"].as_str().is_some_and(|id| !id.contains(access))),
            INVALID
        );
        Ok(rows)
    }
}

pub(super) async fn models(access: &str) -> Result<Vec<Value>> {
    Console::default().fetch(access).await
}
