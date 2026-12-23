use super::desktop::{get, origin};
use super::{catalog, DiscoveredModels, ResponseError};
use regex::Regex;
use reqwest::Client;
use serde::{
    de::{Error, IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::json;
use std::{collections::BTreeMap, fmt, sync::LazyLock};

pub(super) const BASE: &str = "http://127.0.0.1:11434/v1";
pub(super) const PROVIDER: &str = "ollama";

const MAX_TAGS: usize = 4096;
const VERSION_LIMIT: usize = 4096;
const TAGS_LIMIT: usize = 2 * 1024 * 1024;

static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\Av?[0-9]+(?:\.[0-9]+){1,3}(?:-[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?(?:\+[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?\z")
        .expect("fixed desktop version format")
});

fn part(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !text.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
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
        .any(|prefix| text.starts_with(prefix))
}

pub(super) fn valid(model: &str) -> bool {
    if !model.is_ascii() || !catalog::valid_name(model) {
        return false;
    }
    let lower = model.to_ascii_lowercase();
    let path = if let Some(name) = lower.strip_suffix(":cloud") {
        name
    } else if let Some(stem) = lower.strip_suffix("-cloud") {
        match stem.split_once(':') {
            Some((name, tag)) if part(tag) => name,
            Some(_) => return false,
            None => stem,
        }
    } else {
        return false;
    };
    let name = match path.split_once('/') {
        Some((owner, name)) if part(owner) && !owner.contains('.') && owner != "localhost" => name,
        Some(_) => return false,
        None => path,
    };
    part(name)
        && !matches!(name, "authorization" | "bearer" | "token")
        && variant1_runtime::display::text(&model.into(), model.len(), false) == model
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    #[serde(deserialize_with = "tags")]
    models: Vec<String>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(flatten)]
    fields: Names,
}

#[derive(Deserialize)]
struct Names {
    name: Option<String>,
    model: Option<String>,
    error: Option<IgnoredAny>,
}

fn tags<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    struct Tags;
    impl<'de> Visitor<'de> for Tags {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded list of desktop tags")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
            let mut seen = BTreeMap::new();
            let mut count = 0;
            while let Some(row) = rows.next_element::<Row>()? {
                count += 1;
                if count > MAX_TAGS {
                    return Err(A::Error::custom("too many desktop tags"));
                }
                let name = row.fields.name.filter(|id| !id.is_empty());
                let model = row.fields.model.filter(|id| !id.is_empty());
                let conflict = row.fields.error.is_some()
                    || (name.is_some() && model.is_some() && name != model);
                for id in [name, model].into_iter().flatten().filter(|id| valid(id)) {
                    let slot = seen
                        .entry(id.to_ascii_lowercase())
                        .or_insert_with(|| Some(id.clone()));
                    if conflict || slot.as_ref() != Some(&id) {
                        *slot = None;
                    }
                }
            }
            Ok(seen.into_values().flatten().collect())
        }
    }
    deserializer.deserialize_seq(Tags)
}

async fn inventory(client: &Client, origin: &str) -> Result<Vec<String>, u16> {
    let version: Version = get(client, format!("{origin}/api/version"), 2, VERSION_LIMIT).await?;
    if version.version.len() > 96 || !VERSION.is_match(&version.version) {
        return Err(200);
    }
    let listing: Listing = get(client, format!("{origin}/api/tags"), 8, TAGS_LIMIT).await?;
    Ok(listing.models)
}

pub(super) async fn discover(client: &Client, base: &str) -> DiscoveredModels {
    let result = match origin(base, BASE) {
        Some(url) => inventory(client, url).await,
        None => Err(0),
    };
    match result {
        Ok(mut models) => {
            models.truncate(catalog::MAX_MODELS);
            DiscoveredModels {
                details: models.iter().map(|id| json!({"id":id})).collect(),
                models: Some(models),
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

pub(super) async fn require(client: &Client, base: &str, model: &str) -> Result<(), ResponseError> {
    let url = origin(base, BASE)
        .filter(|_| valid(model))
        .ok_or(ResponseError::Configuration)?;
    match inventory(client, url).await {
        Ok(models) if models.iter().any(|id| id.eq_ignore_ascii_case(model)) => Ok(()),
        Ok(_) => Err(ResponseError::Configuration),
        Err(0 | 200) => Err(ResponseError::Transport),
        Err(status) => Err(ResponseError::Status(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::desktop::fixture::{client, Helper};
    use super::*;
    use axum::{
        body::{Body, Bytes},
        http::StatusCode,
        response::{IntoResponse, Redirect, Response},
        Json,
    };
    use serde_json::Value;

    const TAG: &str = "gemma4:31b-cloud";
    const PROBES: [&str; 2] = ["/api/version", "/api/tags"];

    fn version() -> Response {
        Json(json!({"version":"0.15.1-rc.2+fixture"})).into_response()
    }

    fn rows(models: Value) -> Response {
        Json(json!({"models":models})).into_response()
    }

    #[test]
    fn only_cloud_tags_and_exact_test_loopback_origins_are_eligible() {
        assert_eq!(PROVIDER, "ollama");
        assert_eq!(BASE, "http://127.0.0.1:11434/v1");
        for id in [
            TAG,
            "qwen3.5:cloud",
            "example/gpt-oss:20b-cloud",
            "MODEL-CLOUD",
            "a:b-cloud",
        ] {
            assert!(valid(id));
        }
        for bad in [
            "",
            "local:latest",
            "cloud",
            ":cloud",
            "-cloud",
            "a:-cloud",
            "a:b:cloud",
            "a:cloud/other-cloud",
            "a..b-cloud",
            "a//x:cloud",
            "/x:cloud",
            "../x:cloud",
            "a/../x:cloud",
            "localhost/x:cloud",
            "example.invalid/x:cloud",
            "https://x:cloud",
            "x:cloud\n",
            "x:cloud ",
            "a\0b-cloud",
            "α:cloud",
            "x?key=abc-cloud",
            "sk-demo:cloud",
            "vendor/ghp_demo:cloud",
            "api_key:private-cloud",
            "eyJprivateaaaa.aaaaabbbb.aaaaabbbb:cloud",
            &"a".repeat(301),
        ] {
            assert!(!valid(bad));
        }
        for invalid in [
            BASE,
            "https://127.0.0.1:47000/v1",
            "http://localhost:47000/v1",
            "http://[::1]:47000/v1",
            "http://127.0.0.1:0/v1",
            "http://127.0.0.1:011434/v1",
            "http://127.0.0.1:47000/v1/",
            "http://127.0.0.1:47000/v1?custom=/v1",
            "http://127.0.0.1:47000@other.invalid/v1",
        ] {
            assert!(origin(invalid, BASE).is_none());
        }
    }

    #[tokio::test]
    async fn listing_filters_local_models_and_exposes_only_sorted_identifiers() {
        let server = Helper::start(vec![
            version(),
            rows(json!([
                {"name":"qwen2.5:3b"}, {"name":"Qwen3.5:Cloud","context_length":1000000},
                {"model":TAG,"details":{"label":"private"}}, {"name":TAG,"model":TAG},
                {"name":"bad:cloud", "model":"other:cloud"}, {"name":"other:cloud"},
                {"name":"secret:fixture-cloud"}, {"name":"bad\nid-cloud"},
                {"name":"failed:cloud","error":"private"}
            ])),
        ])
        .await;
        let result = discover(&client(), &server.base).await;
        assert_eq!(result.status, 200);
        assert_eq!(result.models.unwrap(), [TAG, "Qwen3.5:Cloud"]);
        assert_eq!(
            result.details,
            [json!({"id":TAG}), json!({"id":"Qwen3.5:Cloud"})]
        );
        server.check(&PROBES);
    }

    #[tokio::test]
    async fn generation_requires_a_fresh_unambiguous_pull() {
        let server = Helper::start(vec![
            version(),
            rows(json!([{"name":TAG}])),
            version(),
            rows(json!([{"name":"local:latest"}])),
            version(),
            rows(json!([{"name":TAG},{"name":TAG.to_uppercase()},{"name":TAG}])),
            version(),
            rows(json!([{"model":TAG},{"name":TAG,"model":"local:latest"}])),
            version(),
            StatusCode::SERVICE_UNAVAILABLE.into_response(),
        ])
        .await;
        let client = client();
        let denied = Err(ResponseError::Configuration);
        assert_eq!(
            require(&client, &server.base, "gemma4:latest").await,
            denied
        );
        assert_eq!(
            require(&client, &format!("{}/", server.base), TAG).await,
            denied
        );
        server.check(&[]);
        assert_eq!(
            require(&client, &server.base, &TAG.to_uppercase()).await,
            Ok(())
        );
        for _ in 0..3 {
            assert_eq!(require(&client, &server.base, TAG).await, denied);
        }
        assert_eq!(
            require(&client, &server.base, TAG).await,
            Err(ResponseError::Status(503))
        );
        server.check(&PROBES.repeat(5));
    }

    #[tokio::test]
    async fn only_a_valid_listing_can_confirm_an_empty_inventory() {
        let client = client();
        for tags in [json!([]), json!([{"name":"qwen:3b"}])] {
            let helper = Helper::start(vec![version(), rows(tags)]).await;
            let result = discover(&client, &helper.base).await;
            assert_eq!(result.models, Some(vec![]));
            assert!(result.details.is_empty());
            assert_eq!(result.status, 200);
            helper.check(&PROBES);
        }
        for data in [
            r#"{"models":null}"#,
            r#"{"models":[],"error":"private"}"#,
            r#"{"models":[],"models":[{"name":"x:cloud"}]}"#,
            r#"{"models":[{"name":"x:cloud","name":"y:cloud"}]}"#,
            r#"{"models":[["a:cloud","a:cloud"]]}"#,
            r#"{"models":[{"name":true}]}"#,
            r#"{"models":[{"model":"x:cloud"}]}trailing"#,
        ] {
            assert!(serde_json::from_str::<Listing>(data).is_err());
        }
    }

    #[tokio::test]
    async fn redirects_and_bad_versions_stop_the_probe_chain() {
        for (response, status) in [
            (Redirect::temporary("/api/tags").into_response(), 307),
            (StatusCode::UNAUTHORIZED.into_response(), 401),
            (StatusCode::PARTIAL_CONTENT.into_response(), 206),
            (Json(json!({})).into_response(), 200),
            (Json(json!({"version":"bad"})).into_response(), 200),
            (
                Json(json!({"version":"1.0", "error":"private"})).into_response(),
                200,
            ),
            (Json(json!(["1.0"])).into_response(), 200),
            (
                format!("{{\"version\":\"1.0\"}}{}", " ".repeat(VERSION_LIMIT)).into_response(),
                200,
            ),
        ] {
            let helper = Helper::start(vec![response]).await;
            let result = discover(&client(), &helper.base).await;
            assert_eq!(result.status, status);
            assert!(result.models.is_none() && result.details.is_empty());
            helper.check(&PROBES[..1]);
        }
    }

    #[tokio::test]
    async fn tag_failures_keep_the_wire_status_without_following_redirects() {
        for (reply, status) in [
            (Redirect::temporary("/v1/models").into_response(), 307),
            (StatusCode::TOO_MANY_REQUESTS.into_response(), 429),
            (Json(json!({"models":false})).into_response(), 200),
        ] {
            let helper = Helper::start(vec![version(), reply]).await;
            let result = discover(&client(), &helper.base).await;
            assert_eq!(result.status, status);
            assert!(result.models.is_none() && result.details.is_empty());
            helper.check(&PROBES);
        }
        let helper = Helper::start(vec![
            version(),
            Json(json!({"error":"private"})).into_response(),
        ])
        .await;
        assert_eq!(
            require(&client(), &helper.base, TAG).await,
            Err(ResponseError::Transport)
        );
        helper.check(&PROBES);
    }

    #[tokio::test]
    async fn public_limit_is_applied_after_the_last_alias_is_checked() {
        let mut tags: Vec<_> = (0..catalog::MAX_MODELS + 2)
            .map(|n| json!({"name":format!("demo-{n:04}:cloud")}))
            .collect();
        tags.push(json!({"name":"DEMO-0000:cloud"}));
        let helper = Helper::start(vec![version(), rows(Value::Array(tags))]).await;
        let result = discover(&client(), &helper.base).await;
        assert_eq!(result.models.unwrap().len(), catalog::MAX_MODELS);
        assert_eq!(result.details.len(), catalog::MAX_MODELS);
        assert_eq!(result.details[0]["id"], "demo-0001:cloud");
        helper.check(&PROBES);
    }

    #[tokio::test]
    async fn even_chunked_bodies_and_large_listings_must_stay_within_limits() {
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(br#"{"models":[]}"#)),
            Ok(Bytes::from(vec![b' '; TAGS_LIMIT])),
        ]);
        let helper = Helper::start(vec![version(), Response::new(Body::from_stream(chunks))]).await;
        let result = discover(&client(), &helper.base).await;
        assert_eq!(result.status, 200);
        assert!(result.models.is_none());
        helper.check(&PROBES);
        let too_many = vec![json!({"name":TAG}); MAX_TAGS + 1];
        assert!(serde_json::from_value::<Listing>(json!({"models":too_many})).is_err());
    }
}
