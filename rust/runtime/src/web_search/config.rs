use super::*;
use std::sync::LazyLock;

static PROVIDERS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    vec![
        json!({"id":"variant1","name":"VARIANT-1 Search","auth":"none","description":"Free in-process metasearch across public engines.","signup_url":"","env_vars":[],"keyless":true}),
        json!({"id":"ddgs","name":"DuckDuckGo","auth":"none","description":"Free DuckDuckGo HTML search.","signup_url":"","env_vars":[],"keyless":true}),
        json!({"id":"brave-free","name":"Brave Search","auth":"api_key","description":"Brave's independent web index and free API tier.","signup_url":"https://brave.com/search/api/","env_vars":["BRAVE_SEARCH_API_KEY","BRAVE_API_KEY"],"keyless":false}),
        json!({"id":"exa","name":"Exa","auth":"optional","description":"Semantic web search; anonymous MCP or paid API key.","signup_url":"https://exa.ai","env_vars":["EXA_API_KEY"],"keyless":true}),
        json!({"id":"firecrawl","name":"Firecrawl","auth":"optional","description":"Web search through Firecrawl's cloud or self-hosted API.","signup_url":"https://firecrawl.dev","env_vars":["FIRECRAWL_API_KEY"],"keyless":true}),
        json!({"id":"keenable","name":"Keenable","auth":"optional","description":"AI-oriented search with a public anonymous tier.","signup_url":"https://keenable.ai","env_vars":["KEENABLE_API_KEY"],"keyless":true}),
        json!({"id":"parallel","name":"Parallel","auth":"optional","description":"Agentic web search; anonymous MCP or paid API key.","signup_url":"https://parallel.ai","env_vars":["PARALLEL_API_KEY"],"keyless":true}),
        json!({"id":"searxng","name":"SearXNG","auth":"endpoint","description":"Self-hosted or VARIANT-1-managed metasearch.","signup_url":"https://docs.searxng.org","env_vars":[],"keyless":true}),
        json!({"id":"tavily","name":"Tavily","auth":"optional","description":"Search API for agents with keyed and explicit keyless access.","signup_url":"https://app.tavily.com/home","env_vars":["TAVILY_API_KEY"],"keyless":true}),
        json!({"id":"xai","name":"xAI Web Search","auth":"shared","description":"Grok's server-side agentic web search.","signup_url":"https://console.x.ai","env_vars":["XAI_API_KEY"],"keyless":false,"shared_provider":"xai"}),
    ]
});

#[derive(Clone)]
pub(super) struct Settings {
    pub provider: &'static str,
    pub engines: Vec<&'static str>,
    pub base: Option<Url>,
    pub language: String,
    pub searx_engines: String,
    pub xai_model: String,
    pub xai_timeout: Duration,
    pub mcp_session: String,
    pub ddg: Url,
    pub bing: Url,
}

pub(super) fn session_id() -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("web search session unavailable"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(nonce)))
}

fn engines(value: &Value) -> Result<Vec<&'static str>> {
    let names = match value {
        Value::Null => return Ok(vec!["ddg", "bing"]),
        Value::String(text) => text.split(',').collect::<Vec<_>>(),
        Value::Array(items) => items
            .iter()
            .map(|v| v.as_str().context("invalid VARIANT-1 Search engine"))
            .collect::<Result<Vec<_>>>()?,
        _ => bail!("VARIANT-1 Search engines must be a list or comma-separated string"),
    };
    let mut result = Vec::new();
    for name in names {
        let engine = match name.trim().to_ascii_lowercase().as_str() {
            "" => continue,
            "ddg" => "ddg",
            "bing" => "bing",
            _ => bail!("unknown VARIANT-1 Search engine"),
        };
        if !result.contains(&engine) {
            result.push(engine);
        }
    }
    ensure!(
        !result.is_empty(),
        "VARIANT-1 Search needs at least one configured engine"
    );
    Ok(result)
}

fn option<'a>(block: &'a Value, name: &str, default: &'a str) -> Result<&'a str> {
    let value = match &block[name] {
        Value::Null => default,
        other => other
            .as_str()
            .context("invalid web search configuration")?
            .trim(),
    };
    ensure!(
        value.len() <= 4096 && !value.chars().any(char::is_control),
        "invalid web search configuration"
    );
    Ok(value)
}

impl Settings {
    pub fn new(config: &Value) -> Result<Self> {
        ensure!(
            config.is_null() || config.is_object(),
            "web search configuration must be an object"
        );
        ensure!(
            config["enabled"].is_null() || config["enabled"].is_boolean(),
            "invalid web search enablement"
        );
        let raw = option(config, "provider", "")?.to_ascii_lowercase();
        let name = match raw.as_str() {
            _ if config["enabled"] == false => "disabled",
            "" | "disabled" | "none" => "disabled",
            "brave" => "brave-free",
            "ddg" => "ddgs",
            name => name,
        };
        let provider = if name == "disabled" {
            "disabled"
        } else {
            PROVIDERS
                .iter()
                .find_map(|row| row["id"].as_str().filter(|v| *v == name))
                .context("unknown web search provider")?
        };
        let engines = if provider == "variant1" {
            engines(&config["variant1"]["engines"])?
        } else {
            vec!["ddg", "bing"]
        };
        let block = &config[provider];
        ensure!(
            block.is_null() || block.is_object(),
            "invalid web search provider configuration"
        );
        let default_base = match provider {
            "searxng" => "http://127.0.0.1:8888",
            "tavily" => "https://api.tavily.com",
            "firecrawl" => "https://api.firecrawl.dev",
            "xai" => "https://api.x.ai/v1",
            _ => "",
        };
        let base = if default_base.is_empty() {
            None
        } else {
            let raw = option(block, "base_url", default_base)?;
            let url = http::valid_url(raw)
                .context("web search base_url must be a complete http(s) URL")?;
            ensure!(
                url.query().is_none() && url.fragment().is_none(),
                "invalid web search base_url"
            );
            Some(url)
        };
        let searx = if provider == "searxng" {
            block
        } else {
            &Value::Null
        };
        let xai = if provider == "xai" {
            block
        } else {
            &Value::Null
        };
        Ok(Self {
            provider,
            engines,
            base,
            language: option(searx, "language", "en")?.to_owned(),
            searx_engines: option(searx, "engines", "")?.to_owned(),
            xai_model: option(xai, "model", "grok-4.6")?.to_owned(),
            xai_timeout: Duration::from_secs(xai["timeout"].as_u64().unwrap_or(90).clamp(1, 180)),
            mcp_session: session_id()?,
            ddg: Url::parse("https://html.duckduckgo.com/html/")?,
            bing: Url::parse("https://www.bing.com/search")?,
        })
    }

    pub fn enabled(&self) -> Result<()> {
        ensure!(
            self.provider != "disabled",
            "web search is disabled until a provider is explicitly configured"
        );
        Ok(())
    }

    pub fn endpoint(&self, path: &str) -> Result<Url> {
        let mut base = self.base.clone().context("missing web search base_url")?;
        base.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid web search base_url"))?
            .pop_if_empty()
            .extend(path.trim_matches('/').split('/'));
        Ok(base)
    }

    pub fn status(&self, credential: bool, variant1: Value) -> Value {
        let mut providers = PROVIDERS.clone();
        for row in &mut providers {
            let active = row["id"] == self.provider;
            row["active"] = active.into();
            row["configured"] = (active && credential).into();
            row["available"] = (active && (credential || row["keyless"] == true)).into();
            row["config"] = json!({});
            if active && self.provider == "variant1" {
                row["config"]["engines"] = json!(self.engines);
            }
        }
        let searx = if self.provider == "searxng" {
            self.base
                .as_ref()
                .map(|url| url.origin().ascii_serialization())
        } else {
            None
        };
        json!({
            "provider":self.provider,"providers":providers,"variant1":variant1,
            "searxng":{"base_url":searx,"autostart":false,"managed":false,"owned":false},
            "brave":{"has_api_key":self.provider=="brave-free" && credential},
            "tavily":{"has_api_key":self.provider=="tavily" && credential},
        })
    }
}
