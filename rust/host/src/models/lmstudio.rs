use super::desktop::{detail, get_authorized, origin};
use super::{catalog, DiscoveredModels, ResponseError};
use reqwest::{header::HeaderValue, Client};
use serde::{
    de::{Error, IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt};
use zeroize::Zeroizing;

pub(super) const BASE: &str = "http://127.0.0.1:1234/v1";
pub(super) const PROVIDER: &str = "lmstudio";

fn segment(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(b))
        && !matches!(part, "localhost" | "authorization" | "bearer" | "token")
        && ![
            "sk-",
            "xai-",
            "ghp_",
            "github_pat_",
            "glpat-",
            "hf_",
            "aiza",
            "akia",
        ]
        .iter()
        .any(|prefix| part.starts_with(prefix))
}

pub(super) fn valid(id: &str) -> bool {
    if !id.is_ascii() || !catalog::valid_name(id) {
        return false;
    }
    let lower = id.to_ascii_lowercase();
    let name = match lower.split_once('/') {
        Some((owner, name)) if segment(owner) => name,
        Some(_) => return false,
        None => lower.as_str(),
    };
    let name = match name.split_once(':') {
        Some((name, instance))
            if instance
                .parse::<u32>()
                .is_ok_and(|n| n > 0 && n.to_string() == instance) =>
        {
            name
        }
        Some(_) => return false,
        None => name,
    };
    let name = match name.split_once('@') {
        Some((name, quant)) if segment(quant) && quant.bytes().any(|b| b.is_ascii_digit()) => name,
        Some(_) => return false,
        None => name,
    };
    let stem = name.strip_suffix(".gguf").unwrap_or(name);
    stem.bytes().any(|b| b.is_ascii_alphabetic())
        && stem
            .split('.')
            .enumerate()
            .all(|(n, part)| segment(part) && (n == 0 || part.bytes().any(|b| b.is_ascii_digit())))
        && variant1_runtime::display::text(&id.into(), id.len(), false) == id
}

#[derive(Deserialize)]
struct Listing {
    object: Option<String>,
    error: Option<IgnoredAny>,
    has_more: Option<bool>,
    #[serde(deserialize_with = "rows")]
    data: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(deserialize_with = "identifier")]
    id: Zeroizing<String>,
    object: Option<String>,
    error: Option<IgnoredAny>,
    #[serde(flatten)]
    fields: Fields,
}

#[derive(Deserialize)]
struct Fields {
    #[serde(alias = "context_window", alias = "inputTokenLimit")]
    context_length: Option<u64>,
}

fn identifier<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

fn rows<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Row>, D::Error> {
    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = Vec<Row>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded list of LM Studio models")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(row) = rows.next_element::<Row>()? {
                if entries.len() == 4096 {
                    return Err(A::Error::custom("too many LM Studio models"));
                }
                entries.push(row);
            }
            Ok(entries)
        }
    }
    d.deserialize_seq(Rows)
}

struct Server<'a> {
    root: &'a str,
    bearer: Option<&'a HeaderValue>,
    token: Option<&'a str>,
}

impl<'a> Server<'a> {
    fn new(base: &'a str, bearer: Option<&'a HeaderValue>) -> Option<Self> {
        let root = origin(base, BASE)?;
        let token = match bearer {
            None => None,
            Some(value) if value.is_sensitive() => {
                let text = value.to_str().ok()?.strip_prefix("Bearer ")?;
                if !(1..=16 * 1024).contains(&text.len())
                    || !text.bytes().all(|b| b.is_ascii_graphic() && b != b',')
                {
                    return None;
                }
                Some(text)
            }
            _ => return None,
        };
        Some(Self {
            root,
            bearer,
            token,
        })
    }

    fn accepts(&self, id: &str) -> bool {
        id.len() <= 300
            && !self.token.is_some_and(|key| {
                id.as_bytes()
                    .windows(key.len())
                    .any(|window| window.eq_ignore_ascii_case(key.as_bytes()))
            })
            && valid(id)
    }

    async fn inventory(&self, client: &Client) -> Result<Vec<Value>, u16> {
        let listing: Listing = get_authorized(
            client,
            format!("{}/v1/models", self.root),
            20,
            2 * 1024 * 1024,
            self.bearer,
        )
        .await?;
        if listing.error.is_some()
            || listing.has_more == Some(true)
            || listing.object.as_deref().is_some_and(|kind| kind != "list")
        {
            return Err(200);
        }
        let mut seen = BTreeMap::new();
        for row in listing.data {
            if !self.accepts(&row.id) {
                continue;
            }
            let key = row.id.to_ascii_lowercase();
            if seen.contains_key(&key)
                || row.error.is_some()
                || row.object.as_deref().is_some_and(|kind| kind != "model")
            {
                seen.insert(key, None);
                continue;
            }
            let fields = json!({"context_length":row.fields.context_length});
            seen.insert(key, Some(detail(PROVIDER, &row.id, &fields)));
        }
        Ok(seen.into_values().flatten().collect())
    }
}

pub(super) async fn discover(
    client: &Client,
    base: &str,
    bearer: Option<&HeaderValue>,
) -> DiscoveredModels {
    let result = match Server::new(base, bearer) {
        Some(server) => server.inventory(client).await,
        None => Err(0),
    };
    match result {
        Ok(mut details) => {
            details.truncate(catalog::MAX_MODELS);
            DiscoveredModels {
                models: Some(
                    details
                        .iter()
                        .filter_map(|r| r["id"].as_str().map(str::to_owned))
                        .collect(),
                ),
                details,
                status: 200,
            }
        }
        Err(status) => DiscoveredModels {
            models: None,
            details: Vec::new(),
            status,
        },
    }
}

pub(super) async fn require(
    client: &Client,
    base: &str,
    expected: &Value,
    bearer: Option<&HeaderValue>,
) -> Result<(), ResponseError> {
    let server = Server::new(base, bearer).ok_or(ResponseError::Configuration)?;
    let id = expected["id"]
        .as_str()
        .filter(|id| server.accepts(id))
        .ok_or(ResponseError::Configuration)?;
    if detail(PROVIDER, id, expected) != *expected {
        return Err(ResponseError::Configuration);
    }
    match server.inventory(client).await {
        Ok(details) if details.contains(expected) => Ok(()),
        Ok(_) => Err(ResponseError::Configuration),
        Err(0 | 200) => Err(ResponseError::Transport),
        Err(status) => Err(ResponseError::Status(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::desktop::fixture::{client, Helper};
    use axum::{
        http::StatusCode,
        response::{IntoResponse, Redirect, Response},
        Json,
    };

    const BEARER: &str = "Bearer synthetic-local-fixture";
    const MODEL: &str = "publisher/model:2";
    const PATH: &str = "/v1/models";

    fn sensitive(text: &'static str) -> HeaderValue {
        let mut value = HeaderValue::from_static(text);
        value.set_sensitive(true);
        value
    }

    fn listing(data: Value) -> Response {
        Json(json!({"object":"list","data":data})).into_response()
    }

    #[test]
    fn only_local_model_identifiers_and_exact_test_origins_are_accepted() {
        assert_eq!(PROVIDER, "lmstudio");
        assert_eq!(BASE, "http://127.0.0.1:1234/v1");
        for name in [
            "local-model",
            MODEL,
            "qwen/qwen2.5-coder-7b-instruct",
            "LMstudio-community/Qwen2.5-7B-Instruct.Q4_K_M.gguf",
            "meta-llama/llama-3.1-8b@q4_k_m:2",
            "gpt-oss-20b@fp16",
        ] {
            assert!(valid(name));
        }
        for id in [
            "",
            "/path/model",
            "a//b",
            "c:\\models\\a",
            "a/../b",
            "file:///tmp/model",
            "http://127.0.0.1:1234/v1",
            "localhost:1234",
            "example.invalid/model",
            "a:b:c",
            "user@example.invalid",
            "owner/model@",
            "model:02",
            "model:0",
            "model?api_key=key",
            " local-model",
            "model\r\n",
            "user/sk-sensitive",
            "hf_private",
            "model%2Fother",
        ] {
            assert!(!valid(id));
        }
        for url in [
            BASE,
            "http://127.0.0.1:8645/v1",
            "http://127.0.0.1:11434/v1",
            "https://127.0.0.1:47201/v1",
            "http://localhost:47201/v1",
            "http://127.0.0.1:47201@other.invalid/v1",
        ] {
            assert!(Server::new(url, None).is_none());
        }
    }

    #[tokio::test]
    async fn anonymous_list_exposes_only_scoped_ids_and_optional_reported_context() {
        let helper = Helper::start(vec![
            listing(json!([
                {"id":MODEL,"object":"model","context_length":16384,"owned_by":"private",
                 "supported_parameters":["reasoning"],"reasoning":{"mandatory":true}},
                {"id":"local-model","display_name":"private","capabilities":["tools"]},
                {"id":"other","object":"user"},{"id":"sk-private"},{"id":"bad\nid"}
            ])),
            listing(json!([])),
        ])
        .await;
        let client = client();
        let result = discover(&client, &helper.base, None).await;
        assert_eq!(result.status, 200);
        assert_eq!(result.models.unwrap(), ["local-model", MODEL]);
        assert_eq!(
            result.details,
            [
                json!({"id":"local-model"}),
                json!({"id":MODEL,"context_length":16384})
            ]
        );
        let empty = discover(&client, &helper.base, None).await;
        assert_eq!(empty.models, Some(Vec::new()));
        assert!(empty.details.is_empty());
        helper.check(&[PATH, PATH]);
    }

    #[tokio::test]
    async fn managed_authorization_is_bound_to_one_origin_and_never_reflected() {
        let data = json!([
            {"id":"synthetic-local-fixture"}, {"id":"owner/extra-SYNTHETIC-LOCAL-FIXTURE"},
            {"id":MODEL,"context_window":8192,"description":"synthetic-local-fixture"}
        ]);
        let helper = Helper::start(vec![listing(data.clone()), listing(data)]).await;
        let client = client();
        let auth = sensitive(BEARER);
        let result = discover(&client, &helper.base, Some(&auth)).await;
        assert_eq!(result.models.unwrap(), [MODEL]);
        assert_eq!(result.details, [json!({"id":MODEL,"context_length":8192})]);
        assert_eq!(
            require(&client, &helper.base, &result.details[0], Some(&auth)).await,
            Ok(())
        );
        helper.check_authorized(&[PATH, PATH], BEARER);
    }

    #[tokio::test]
    async fn malformed_headers_or_untrusted_route_fields_prevent_even_the_probe() {
        let client = client();
        let helper = Helper::start(vec![]).await;
        let expected = json!({"id":MODEL});
        let denied = Err(ResponseError::Configuration);
        for invalid in [
            HeaderValue::from_static(BEARER),
            sensitive("Basic credential"),
            sensitive("Bearer "),
            sensitive("Bearer two words"),
            sensitive("Bearer two,values"),
        ] {
            let result = discover(&client, &helper.base, Some(&invalid)).await;
            assert_eq!(result.status, 0);
            assert!(result.models.is_none());
            assert_eq!(
                require(&client, &helper.base, &expected, Some(&invalid)).await,
                denied
            );
        }
        let auth = sensitive(BEARER);
        for invalid in [
            json!({"id":"../invalid"}),
            json!({"id":"synthetic-local-fixture"}),
            json!({"id":MODEL,"display_name":"untrusted"}),
            json!({"id":MODEL,"context_length":-1}),
        ] {
            assert_eq!(
                require(&client, &helper.base, &invalid, Some(&auth)).await,
                denied
            );
        }
        assert_eq!(
            require(
                &client,
                &format!("{}/", helper.base),
                &expected,
                Some(&auth)
            )
            .await,
            denied
        );
        helper.check(&[]);
    }

    #[tokio::test]
    async fn every_send_requires_a_fresh_unique_exact_model_and_context() {
        let expected = json!({"id":MODEL,"context_length":4096});
        let helper = Helper::start(vec![
            listing(json!([expected])),
            listing(json!([])),
            listing(json!([{"id":"publisher/model","context_length":4096}])),
            listing(json!([{"id":"Publisher/model:2","context_length":4096}])),
            listing(json!([{"id":MODEL}])),
            listing(json!([{"id":MODEL,"context_length":8192}])),
            listing(json!([expected, expected])),
            listing(json!([expected,{"id":"Publisher/model:2","context_length":8192},expected])),
            listing(json!([expected,{"id":MODEL,"error":"private"}])),
        ])
        .await;
        let client = client();
        assert_eq!(
            require(&client, &helper.base, &expected, None).await,
            Ok(())
        );
        for _ in 0..8 {
            assert_eq!(
                require(&client, &helper.base, &expected, None).await,
                Err(ResponseError::Configuration)
            );
        }
        helper.check(&[PATH; 9]);
    }

    #[tokio::test]
    async fn authorization_failures_and_redirects_cannot_trigger_anonymous_retry() {
        let helper = Helper::start(vec![
            Redirect::temporary("/unexpected").into_response(),
            StatusCode::UNAUTHORIZED.into_response(),
            Json(json!({"data":[],"error":"private"})).into_response(),
            Json(json!({"data":[{"id":MODEL}],"has_more":true})).into_response(),
        ])
        .await;
        let auth = sensitive(BEARER);
        let client = client();
        let result = discover(&client, &helper.base, Some(&auth)).await;
        assert_eq!(result.status, 307);
        assert!(result.models.is_none());
        for error in [
            ResponseError::Status(401),
            ResponseError::Transport,
            ResponseError::Transport,
        ] {
            assert_eq!(
                require(&client, &helper.base, &json!({"id":MODEL}), Some(&auth)).await,
                Err(error)
            );
        }
        helper.check_authorized(&[PATH; 4], BEARER);
    }

    #[test]
    fn ambiguous_wire_fields_and_oversize_lists_are_rejected() {
        for raw in [
            r#"{"data":[],"data":[]}"#,
            r#"{"data":[{"id":"a","id":"b"}]}"#,
            r#"{"data":[{"id":"a","context_length":10,"context_length":20}]}"#,
            r#"{"data":[{"id":"a","context_length":10,"context_window":20}]}"#,
            r#"{"data":[["a",null]]}"#,
        ] {
            assert!(serde_json::from_str::<Listing>(raw).is_err());
        }
        let huge = vec![json!({"id":"demo"}); 4097];
        assert!(serde_json::from_value::<Listing>(json!({"data":huge})).is_err());
    }
}
