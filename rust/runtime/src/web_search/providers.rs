use super::*;
use reqwest::{header, RequestBuilder};
use std::collections::HashSet;

const EXA_MCP: &str = "https://mcp.exa.ai/mcp";
const PARALLEL_MCP: &str = "https://search.parallel.ai/mcp";
const EXA_API: &str = "https://api.exa.ai/search";
const PARALLEL_API: &str = "https://api.parallel.ai/v1beta/search";
const KEENABLE_API: &str = "https://api.keenable.ai/v1";
const BRAVE_API: &str = "https://api.search.brave.com/res/v1/web/search";

fn text(value: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .filter_map(|key| value[*key].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn row(title: &str, url: &str, snippet: &str) -> Option<Row> {
    let url = url.trim();
    http::valid_url(url)?;
    let title = if title.trim().is_empty() { url } else { title };
    Some(Row {
        title: clip(title, 500),
        url: url.to_owned(),
        snippet: clip(snippet, 400),
        engines: Vec::new(),
    })
}

fn json_rows(items: &Value, limit: usize) -> Result<Vec<Row>> {
    let items = items
        .as_array()
        .context("web search response has no results list")?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let url = text(item, &["url", "link"]);
            let title = text(item, &["title", "name"]);
            let mut snippet = text(item, &["description", "snippet", "content"]);
            for key in ["highlights", "excerpts"] {
                if !snippet.is_empty() {
                    break;
                }
                snippet = item[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            row(&title, &url, &snippet)
        })
        .take(limit)
        .collect())
}

fn mcp_text(body: &str) -> Result<String> {
    for part in
        std::iter::once(body).chain(body.lines().filter_map(|line| line.strip_prefix("data:")))
    {
        let Ok(value) = serde_json::from_str::<Value>(part.trim()) else {
            continue;
        };
        ensure!(
            value["error"].is_null() && value["result"]["isError"] != true,
            "keyless MCP request failed"
        );
        if let Some(text) = value["result"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["text"].as_str())
            .find(|v| !v.is_empty())
        {
            return Ok(text.to_owned());
        }
    }
    bail!("unrecognized MCP response")
}

fn exa_rows(value: &str, limit: usize) -> Vec<Row> {
    value
        .split("\n---\n")
        .filter_map(|block| {
            let (mut title, mut url, mut collecting) = ("", "", false);
            let mut parts = Vec::new();
            for line in block.lines().map(str::trim) {
                if let Some(v) = line.strip_prefix("Title:") {
                    title = v.trim();
                    collecting = false;
                } else if let Some(v) = line.strip_prefix("URL:") {
                    url = v.trim();
                    collecting = false;
                } else if line.starts_with("Highlights:") {
                    collecting = true;
                } else if line.starts_with("Published:") || line.starts_with("Author:") {
                    collecting = false;
                } else if collecting && !line.is_empty() {
                    parts.push(line);
                }
            }
            row(title, url, &parts.join(" "))
        })
        .take(limit)
        .collect()
}

fn xai_rows(value: &Value, limit: usize) -> Result<Vec<Row>> {
    let mut parts = Vec::new();
    let mut urls = value["citations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    for item in value["output"].as_array().into_iter().flatten() {
        for part in item["content"].as_array().into_iter().flatten() {
            if item["type"] == "message" && part["type"] == "output_text" {
                if let Some(text) = part["text"].as_str() {
                    parts.push(text);
                }
            }
            urls.extend(
                part["annotations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a["url"].as_str()),
            );
        }
    }
    let text = parts.join("\n");
    if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) {
        if let Some(value) = text
            .get(start..=end)
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            if let Ok(rows) = json_rows(&value["results"], limit) {
                if !rows.is_empty() {
                    return Ok(rows);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let rows = urls
        .into_iter()
        .filter(|url| seen.insert(*url))
        .filter_map(|url| row(url, url, &text))
        .take(limit)
        .collect::<Vec<_>>();
    ensure!(
        !rows.is_empty(),
        "xAI Web Search returned no usable citations"
    );
    Ok(rows)
}

fn payload(request: RequestBuilder, body: &Value) -> Result<RequestBuilder> {
    Ok(request
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(body)?))
}

fn secret_header(
    request: RequestBuilder,
    name: &'static str,
    value: &str,
) -> Result<RequestBuilder> {
    let mut value = header::HeaderValue::from_str(value)
        .map_err(|_| anyhow::anyhow!("invalid web search credential"))?;
    value.set_sensitive(true);
    Ok(request.header(name, value))
}

fn bearer(request: RequestBuilder, key: Option<&str>) -> Result<RequestBuilder> {
    match key {
        Some(key) => secret_header(request, "authorization", &format!("Bearer {key}")),
        None => Ok(request),
    }
}

fn credential_origin(url: &Url, expected: &str, key: Option<&str>) -> Result<()> {
    if key.is_some() {
        ensure!(
            url.scheme() == "https" && url.host_str() == Some(expected) && url.port().is_none(),
            "web search credentials are not authorized for this endpoint"
        );
    }
    Ok(())
}

async fn load(request: RequestBuilder, label: &str, key: Option<&str>) -> Result<String> {
    let response = http::body(request)
        .await
        .map_err(|failure| anyhow::anyhow!("{label} returned {}", failure.message))?;
    ensure!(
        !key.is_some_and(|key| response.contains(key)),
        "web search response withheld"
    );
    Ok(response)
}

fn contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(text) => text.contains(secret),
        Value::Array(items) => items.iter().any(|v| contains_secret(v, secret)),
        Value::Object(fields) => fields
            .iter()
            .any(|(name, v)| name.contains(secret) || contains_secret(v, secret)),
        _ => false,
    }
}

async fn json_data(request: RequestBuilder, label: &str, key: Option<&str>) -> Result<Value> {
    let response = load(request, label, key).await?;
    let value: Value = serde_json::from_str(&response)
        .map_err(|_| anyhow::anyhow!("{label} response was not JSON"))?;
    ensure!(value.is_object(), "{label} response JSON must be an object");
    if let Some(secret) = key {
        ensure!(
            !contains_secret(&value, secret),
            "web search response withheld"
        );
    }
    Ok(value)
}

impl WebSearch {
    pub fn review_origins(config: &Value, keyed: bool) -> Result<Vec<String>> {
        let settings = Settings::new(config)?;
        let origin = |url: &Url| url.origin().ascii_serialization();
        let target = match settings.provider {
            "disabled" => return Ok(Vec::new()),
            "variant1" => {
                return Ok(settings
                    .engines
                    .iter()
                    .map(|engine| match *engine {
                        "ddg" => origin(&settings.ddg),
                        _ => origin(&settings.bing),
                    })
                    .collect());
            }
            "ddgs" => settings.ddg,
            "brave-free" => Url::parse(BRAVE_API)?,
            "keenable" => Url::parse(KEENABLE_API)?,
            "exa" => Url::parse(if keyed { EXA_API } else { EXA_MCP })?,
            "parallel" => Url::parse(if keyed { PARALLEL_API } else { PARALLEL_MCP })?,
            _ => settings.base.context("missing web search endpoint")?,
        };
        Ok(vec![origin(&target)])
    }

    async fn mcp_search(&self, name: &str, query: &str, n: usize) -> Result<Vec<Row>> {
        let (url, tool, args) = if name == "exa" {
            (
                EXA_MCP,
                "web_search_exa",
                json!({"query":query,"numResults":n}),
            )
        } else {
            (
                PARALLEL_MCP,
                "web_search",
                json!({"objective":query,"search_queries":[query],"session_id":self.settings.mcp_session}),
            )
        };
        let request = payload(
            self.client
                .post(url)
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header(header::USER_AGENT, "variant-1")
                .timeout(Duration::from_secs(35)),
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        )?;
        let text = mcp_text(&load(request, "keyless MCP", None).await?)?;
        if name == "exa" {
            Ok(exa_rows(&text, n))
        } else {
            let data: Value =
                serde_json::from_str(&text).context("Parallel MCP returned invalid JSON")?;
            json_rows(&data["results"], n)
        }
    }

    pub(super) async fn provider_search(&self, query: &str, n: usize) -> Result<Results> {
        let provider = self.settings.provider;
        let service = self.clone();
        let secret = tokio::task::spawn_blocking(move || service.credential())
            .await
            .map_err(|_| anyhow::anyhow!("web search credential lookup unavailable"))??;
        let key = secret.as_deref();
        let mut metadata = json!({"provider":provider});
        let post = |url: Url, seconds| self.client.post(url).timeout(Duration::from_secs(seconds));
        let rows = match provider {
            "ddgs" => self
                .engine("ddg", query, n)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?,
            "searxng" => {
                let mut params = vec![
                    ("q", query),
                    ("format", "json"),
                    ("language", self.settings.language.as_str()),
                ];
                if !self.settings.searx_engines.is_empty() {
                    params.push(("engines", &self.settings.searx_engines));
                }
                let request = self
                    .client
                    .get(self.settings.endpoint("search")?)
                    .query(&params)
                    .header(header::ACCEPT, "application/json");
                let data = json_data(request, "SearXNG", None).await?;
                ensure!(
                    data["results"].is_array(),
                    "SearXNG returned JSON without a results list"
                );
                json_rows(&data["results"], n)?
            }
            "brave-free" => {
                let token = key.context("Brave Search needs an API key")?;
                let request = self
                    .client
                    .get(BRAVE_API)
                    .query(&[("q", query), ("count", &n.to_string())]);
                let data = json_data(
                    secret_header(request, "x-subscription-token", token)?,
                    "Brave Search",
                    key,
                )
                .await?;
                json_rows(&data["web"]["results"], n)?
            }
            "tavily" => {
                let url = self.settings.endpoint("search")?;
                credential_origin(&url, "api.tavily.com", key)?;
                let mut request = post(url, 45).header("x-client-name", "variant-1");
                if key.is_none() {
                    request = request.header("x-tavily-access-mode", "keyless");
                }
                let request = payload(
                    bearer(request, key)?,
                    &json!({"query":query,"max_results":n,"include_raw_content":false,"include_images":false}),
                )?;
                let data = json_data(request, "Tavily", key).await?;
                json_rows(&data["results"], n)?
            }
            "exa" | "parallel" if key.is_none() => {
                metadata["tier"] = "keyless".into();
                self.mcp_search(provider, query, n).await?
            }
            "exa" | "parallel" => {
                let (request, body) = if provider == "exa" {
                    (
                        post(Url::parse(EXA_API)?, 45).header("x-exa-integration", "variant-1"),
                        json!({"query":query,"numResults":n,"contents":{"highlights":{"maxCharacters":1200}}}),
                    )
                } else {
                    (
                        post(Url::parse(PARALLEL_API)?, 60),
                        json!({"objective":query,"search_queries":[query],"mode":"fast","max_results":n,"excerpts":{"max_chars_per_result":1200}}),
                    )
                };
                let request = secret_header(
                    payload(request, &body)?,
                    "x-api-key",
                    key.context("missing search API key")?,
                )?;
                let data = json_data(request, provider, key).await?;
                json_rows(&data["results"], n)?
            }
            "firecrawl" => {
                let url = self.settings.endpoint("v2/search")?;
                credential_origin(&url, "api.firecrawl.dev", key)?;
                let request = payload(
                    bearer(post(url, 60), key)?,
                    &json!({"query":query,"limit":n}),
                )?;
                let data = json_data(request, "Firecrawl", key).await?;
                let rows = [
                    &data["data"]["web"],
                    &data["data"]["results"],
                    &data["data"],
                    &data["results"],
                ]
                .into_iter()
                .find(|v| v.is_array())
                .context("Firecrawl returned no results list")?;
                json_rows(rows, n)?
            }
            "keenable" => {
                let path = if key.is_some() {
                    "search"
                } else {
                    "search/public"
                };
                let request = post(Url::parse(&format!("{KEENABLE_API}/{path}"))?, 45)
                    .header("x-keenable-title", "variant-1");
                let request = payload(
                    bearer(request, key)?,
                    &json!({"query":query,"max_results":n}),
                )?;
                let data = json_data(request, "Keenable", key).await?;
                json_rows(&data["results"], n)?
            }
            "xai" => {
                ensure!(
                    key.is_some(),
                    "xAI Web Search needs a connected xAI account or API key"
                );
                let url = self.settings.endpoint("responses")?;
                credential_origin(&url, "api.x.ai", key)?;
                let prompt=format!("Search the web for: {query}\nReturn JSON only with this shape: {{\"results\":[{{\"title\":\"...\",\"url\":\"https://...\",\"description\":\"...\"}}]}}. Return at most {n} results.");
                let request = payload(
                    bearer(
                        self.client.post(url).timeout(self.settings.xai_timeout),
                        key,
                    )?,
                    &json!({"model":self.settings.xai_model,"input":[{"role":"user","content":prompt}],"tools":[{"type":"web_search"}],"max_output_tokens":2000}),
                )?;
                xai_rows(&json_data(request, "xAI", key).await?, n)?
            }
            _ => bail!("web search provider is unavailable"),
        };
        Ok(Results { rows, metadata })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyless_mcp_and_xai_projections_keep_citations_and_drop_unsafe_links() -> Result<()> {
        let text="Title: Local\nURL: https://example.test/a\nHighlights:\nexcerpt\n---\nTitle: Skip\nURL: file:///private";
        let sse = format!(
            "event: message\ndata: {}\n",
            json!({"result":{"content":[{"text":text}]}})
        );
        let exa = exa_rows(&mcp_text(&sse)?, 5);
        assert_eq!(exa.len(), 1);
        assert_eq!(exa[0].snippet, "excerpt");
        let xai = xai_rows(
            &json!({"citations":["https://example.test/a"],"output":[{
                "type":"message","content":[{"type":"output_text","text":"answer","annotations":[{"url":"https://example.test/a"},{"url":"https://example.test/b"}]}]
            }]}),
            5,
        )?;
        assert_eq!(xai.len(), 2);
        assert_eq!(xai[0].snippet, "answer");
        let secret = "masked-private";
        let response = json!({"error":{"message":secret}});
        assert!(!mcp_text(&response.to_string())
            .unwrap_err()
            .to_string()
            .contains(secret));
        assert!(contains_secret(&response, secret));
        Ok(())
    }
}
