use super::desktop::{detail, get, origin};
use super::{catalog, DiscoveredModels, ResponseError};
use reqwest::Client;
use serde::{
    de::{Error, IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt};

pub(super) const BASE: &str = "http://127.0.0.1:8645/v1";
pub(super) const PROVIDER: &str = "hermes";

fn segment(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        && !matches!(value, "localhost" | "authorization" | "bearer" | "token")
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
        .any(|prefix| value.starts_with(prefix))
}

pub(super) fn valid(id: &str) -> bool {
    if !id.is_ascii() || !catalog::valid_name(id) {
        return false;
    }
    let path = id
        .strip_suffix(":free")
        .or_else(|| id.strip_suffix(":paid"))
        .unwrap_or(id)
        .to_ascii_lowercase();
    let name = match path.split_once('/') {
        Some((owner, name)) if segment(owner) && !owner.contains('.') => name,
        Some(_) => return false,
        None => &path,
    };
    segment(name)
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name
            .split('.')
            .skip(1)
            .all(|v| v.as_bytes().first().is_some_and(u8::is_ascii_digit))
        && variant1_runtime::display::text(&id.into(), id.len(), false) == id
}

#[derive(Deserialize)]
struct Health {
    status: String,
    upstream: String,
    authenticated: bool,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Listing {
    object: Option<String>,
    error: Option<IgnoredAny>,
    has_more: Option<bool>,
    #[serde(deserialize_with = "models")]
    data: Vec<Value>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    error: Option<IgnoredAny>,
    #[serde(flatten)]
    fields: Fields,
}

#[derive(Deserialize, Serialize)]
struct Fields {
    #[serde(
        alias = "context_window",
        alias = "inputTokenLimit",
        skip_serializing_if = "Option::is_none"
    )]
    context_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supported_parameters: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Reasoning>,
}

#[derive(Deserialize, Serialize)]
struct Reasoning {
    #[serde(skip_serializing_if = "Option::is_none")]
    mandatory: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_enabled: Option<bool>,
    #[serde(flatten)]
    efforts: Efforts,
}

#[derive(Deserialize, Serialize)]
struct Efforts {
    #[serde(skip_serializing_if = "Option::is_none")]
    supported_efforts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_effort: Option<String>,
}

fn models<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Value>, D::Error> {
    struct Models;
    impl<'de> Visitor<'de> for Models {
        type Value = Vec<Value>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded list of Nous Portal models")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
            let mut seen = BTreeMap::new();
            let mut count = 0;
            while let Some(row) = rows.next_element::<Row>()? {
                count += 1;
                if count > 4096 {
                    return Err(A::Error::custom("too many proxy models"));
                }
                let key = row.id.to_ascii_lowercase();
                if !valid(&key) {
                    continue;
                }
                if seen.contains_key(&key) || row.error.is_some() || !valid(&row.id) {
                    seen.insert(key, None);
                    continue;
                }
                let mut fields = serde_json::to_value(row.fields).map_err(A::Error::custom)?;
                fields["id"] = Value::String(row.id.clone());
                let projected = detail(PROVIDER, &row.id, &fields);
                seen.insert(key, Some(projected));
            }
            Ok(seen.into_values().flatten().collect())
        }
    }
    deserializer.deserialize_seq(Models)
}

async fn inventory(client: &Client, root: &str) -> Result<Vec<Value>, u16> {
    let health: Health = get(client, format!("{root}/health"), 2, 16 * 1024).await?;
    if health.status != "ok"
        || health.upstream != "Nous Portal"
        || !health.authenticated
        || health.error.is_some()
    {
        return Err(200);
    }
    let listing: Listing = get(client, format!("{root}/v1/models"), 20, 2 * 1024 * 1024).await?;
    if listing.error.is_some()
        || listing.has_more == Some(true)
        || listing.object.as_deref().is_some_and(|kind| kind != "list")
    {
        return Err(200);
    }
    Ok(listing.data)
}

pub(super) async fn discover(client: &Client, base: &str) -> DiscoveredModels {
    let result = match origin(base, BASE) {
        Some(root) => inventory(client, root).await,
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
) -> Result<(), ResponseError> {
    let root = origin(base, BASE)
        .filter(|_| expected["id"].as_str().is_some_and(valid))
        .ok_or(ResponseError::Configuration)?;
    match inventory(client, root).await {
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
    use serde_json::json;

    const FREE: &str = "qwen/qwen4-max:free";
    const PAID: &str = "qwen/qwen4-max";
    const PROBES: [&str; 2] = ["/health", "/v1/models"];

    fn health() -> Response {
        Json(json!({"status":"ok","upstream":"Nous Portal","authenticated":true,"account":"private"})).into_response()
    }

    fn listing(rows: Value) -> Response {
        Json(json!({"object":"list","data":rows})).into_response()
    }

    fn model() -> Value {
        json!({
            "id":FREE,"context_length":1_000_000,"supported_parameters":["reasoning","tools"],
            "reasoning":{"mandatory":false,"default_enabled":true,"default_effort":"high",
                "supported_efforts":["xhigh","high","low","none"],"label":"private"},
            "display_name":"private","owned_by":"private"
        })
    }

    #[test]
    fn identifiers_retain_the_exact_route_and_never_contain_an_endpoint_or_key() {
        assert_eq!(PROVIDER, "hermes");
        assert_eq!(BASE, "http://127.0.0.1:8645/v1");
        for id in [
            FREE,
            PAID,
            "qwen/qwen4-max:paid",
            "NousResearch/Hermes-4-405B",
            "meituan/longcat-2.5:free",
            "stepfun/step-3.7-flash:free",
            "Hermes-4-405B",
        ] {
            assert!(valid(id));
        }
        for bad in [
            "",
            "qwen/a:FREE",
            "qwen/a:free:paid",
            ":free",
            "qwen/:free",
            "qwen//a",
            "qwen/a?free",
            "qwen/a#paid",
            "qwen/a:free ",
            "qwen/a\n",
            "qwen/../a",
            "qwen%2Fa",
            "x:y",
            "localhost/model",
            "127.0.0.1/model",
            "example.invalid/model",
            "https://example.invalid/v1",
            "qwen/example.invalid",
            "qwen/sk-private",
            "hf_private",
        ] {
            assert!(!valid(bad));
        }
        for url in [
            BASE,
            "http://127.0.0.1:11434/v1",
            "http://127.0.0.1:1234/v1",
            "http://localhost:47619/v1",
            "https://127.0.0.1:47619/v1",
        ] {
            assert!(origin(url, BASE).is_none());
        }
    }

    #[tokio::test]
    async fn only_verified_nous_health_allows_catalog_requests() {
        for body in [
            json!({"status":"ok","upstream":"Nous Portal", "authenticated":false}),
            json!({"status":"ok","upstream":"Nous Portal", "authenticated":"true"}),
            json!({"status":"ok","upstream":"Nous Portal", "authenticated":1}),
            json!({"status":"ok","upstream":"Nous Portal"}),
            json!({"status":"unhealthy","upstream":"Nous Portal","authenticated":true}),
            json!({"status":"ok","upstream":"Other Nous Portal","authenticated":true}),
            json!({"status":"ok","upstream":"https://nous.example.invalid","authenticated":true}),
            json!({"status":"ok","upstream":"Nous Portal","authenticated":true,"error":"private"}),
        ] {
            let helper = Helper::start(vec![Json(body).into_response()]).await;
            let result = discover(&client(), &helper.base).await;
            assert_eq!(result.status, 200);
            assert!(result.models.is_none() && result.details.is_empty());
            helper.check(&PROBES[..1]);
        }
    }

    #[tokio::test]
    async fn helper_redirects_and_unsuccessful_statuses_are_never_followed_or_retried() {
        let redirect = || Redirect::temporary("/unexpected").into_response();
        for (replies, status) in [
            (vec![redirect()], 307),
            (vec![health(), redirect()], 307),
            (vec![StatusCode::UNAUTHORIZED.into_response()], 401),
            (
                vec![health(), StatusCode::SERVICE_UNAVAILABLE.into_response()],
                503,
            ),
        ] {
            let count = replies.len();
            let helper = Helper::start(replies).await;
            let result = discover(&client(), &helper.base).await;
            assert_eq!(result.status, status);
            assert!(result.models.is_none() && result.details.is_empty());
            helper.check(&PROBES[..count]);
        }
    }

    #[tokio::test]
    async fn only_the_public_context_and_reasoning_contract_is_retained() {
        let free = model();
        let paid = json!({"id":PAID,"context_length":123456,"supported_parameters":["tools"],"token":"private"});
        let helper = Helper::start(vec![
            health(),
            listing(json!([
                free, paid, {"id":"qwen/sk-private"}, {"id":"qwen/model\n"},
                {"id":"other:free","error":"private"}, {"id":"private.example.invalid/model"}
            ])),
        ])
        .await;
        let result = discover(&client(), &helper.base).await;
        assert_eq!(result.status, 200);
        assert_eq!(result.models.unwrap(), [PAID, FREE]);
        assert_eq!(
            result.details,
            [detail(PROVIDER, PAID, &paid), detail(PROVIDER, FREE, &free)]
        );
        assert_eq!(result.details[0]["context_length"], 123456);
        assert_eq!(result.details[1]["context_length"], 1_000_000);
        assert_eq!(
            result.details[1]["supported_parameters"],
            json!(["reasoning"])
        );
        assert_eq!(result.details[1]["reasoning"]["mandatory"], false);
        assert_eq!(result.details[1]["reasoning"]["default_effort"], "high");
        assert!(!format!("{:?}", result.details).contains("private"));
        helper.check(&PROBES);
    }

    #[tokio::test]
    async fn generation_rechecks_the_entire_pinned_route_and_metadata_each_time() {
        let expected = detail(PROVIDER, FREE, &model());
        let mut unchanged = model();
        unchanged["display_name"] = "different private label".into();
        let mut replies = vec![health(), listing(json!([unchanged]))];
        for (field, replacement) in [
            ("/id", json!(PAID)),
            ("/id", json!("Qwen/qwen4-max:free")),
            ("/context_length", json!(123456)),
            ("/reasoning/mandatory", json!(true)),
            ("/reasoning/default_enabled", json!(false)),
            ("/reasoning/supported_efforts", json!(["low", "high"])),
            ("/reasoning/default_effort", json!("low")),
            ("/supported_parameters", json!(["reasoning_effort"])),
        ] {
            let mut changed = model();
            *changed.pointer_mut(field).unwrap() = replacement;
            replies.extend([health(), listing(json!([changed]))]);
        }
        replies.extend([
            health(),
            listing(json!([])),
            health(),
            listing(json!([model()])),
        ]);
        let attempts = replies.len() / 2;
        let helper = Helper::start(replies).await;
        let client = client();
        let denied = Err(ResponseError::Configuration);
        assert_eq!(
            require(&client, &helper.base, &json!({"id":"../bad"})).await,
            denied
        );
        helper.check(&[]);
        assert_eq!(require(&client, &helper.base, &expected).await, Ok(()));
        for _ in 1..attempts - 1 {
            assert_eq!(require(&client, &helper.base, &expected).await, denied);
        }
        let mut paid = expected;
        paid["id"] = PAID.into();
        assert_eq!(require(&client, &helper.base, &paid).await, denied);
        helper.check(&PROBES.repeat(attempts));
    }

    #[tokio::test]
    async fn an_empty_verified_catalog_is_distinct_from_an_incomplete_or_lost_session() {
        let logged_out = Json(json!({
            "status":"ok","upstream":"Nous Portal","authenticated":false
        }))
        .into_response();
        let helper = Helper::start(vec![
            health(),
            listing(json!([])),
            health(),
            Json(json!({"data":[model()],"has_more":true})).into_response(),
            health(),
            Json(json!({"data":[],"error":"private"})).into_response(),
            logged_out,
        ])
        .await;
        let client = client();
        let empty = discover(&client, &helper.base).await;
        assert_eq!(empty.models, Some(Vec::new()));
        assert!(empty.details.is_empty());
        for _ in 0..2 {
            let incomplete = discover(&client, &helper.base).await;
            assert!(incomplete.models.is_none() && incomplete.details.is_empty());
        }
        let expected = detail(PROVIDER, FREE, &model());
        assert_eq!(
            require(&client, &helper.base, &expected).await,
            Err(ResponseError::Transport)
        );
        let mut paths = PROBES.repeat(3);
        paths.push("/health");
        helper.check(&paths);
    }

    #[tokio::test]
    async fn duplicate_or_conflicting_identities_cannot_be_reactivated() {
        let expected = detail(PROVIDER, FREE, &model());
        for duplicate in [
            model(),
            json!({"id":FREE,"context_length":7}),
            json!({"id":"QWEN/qwen4-max:free"}),
        ] {
            let rows = json!([model(), duplicate, model(), {"id":PAID}]);
            let helper = Helper::start(vec![
                health(),
                listing(rows.clone()),
                health(),
                listing(rows),
            ])
            .await;
            let client = client();
            let result = discover(&client, &helper.base).await;
            assert_eq!(result.models.unwrap(), [PAID]);
            assert_eq!(
                require(&client, &helper.base, &expected).await,
                Err(ResponseError::Configuration)
            );
            helper.check(&PROBES.repeat(2));
        }
    }

    #[test]
    fn ambiguous_or_mistyped_capability_fields_in_the_wire_document_fail_closed() {
        for raw in [
            r#"{"data":[{"id":"a","id":"b"}]}"#,
            r#"{"data":[{"id":"a","context_length":123,"context_length":42}]}"#,
            r#"{"data":[{"id":"a","reasoning":{"mandatory":true,"mandatory":false}}]}"#,
            r#"{"data":[{"id":"a","reasoning":{"supported_efforts":["low"],"supported_efforts":[]}}]}"#,
            r#"{"data":[{"id":"a","reasoning":[true,false]}]}"#,
            r#"{"data":[{"id":"a","supported_parameters":"reasoning"}]}"#,
            r#"{"data":[{"id":"a","reasoning":{"mandatory":"true"}}]}"#,
            r#"{"data":[["a", null]]}"#,
            r#"{"data":[],"data":[]}"#,
        ] {
            assert!(serde_json::from_str::<Listing>(raw).is_err());
        }
    }
}
