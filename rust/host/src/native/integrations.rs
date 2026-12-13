use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::Arc;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::connectors::Connectors;
use variant1_runtime::extensions::{Extensions, PluginWorkers};
use variant1_runtime::web_search::WebSearch;

pub(super) struct Integrations {
    pub(super) extensions: Extensions,
    pub(super) plugins: PluginWorkers,
    connectors: Connectors,
    search: WebSearch,
}

fn search_config(profile: &Path) -> Result<Value> {
    let path = profile.join("config/tools.json");
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(e.into()),
    };
    let mut data = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= 4 * 1024 * 1024, "tool settings too large");
    let mut parsed: Value = serde_json::from_slice(&data).context("invalid tool settings")?;
    ensure!(parsed.is_object(), "invalid tool settings");
    Ok(parsed["web_search"].take())
}

impl Integrations {
    pub(super) fn open(
        profile: &Path,
        version: &str,
        executable: &str,
        packaged: bool,
    ) -> Result<Self> {
        let root = profile.join("data");
        let extensions = Extensions::open(&root, version, vec![profile.join("config/plugins")])?;
        let extensions = if packaged {
            extensions.with_worker(executable)?
        } else {
            extensions.with_python(executable)?
        };
        let plugins = PluginWorkers::open(extensions.clone())?;
        let servers = extensions.clone();
        let capabilities = extensions.clone();
        let workers = plugins.clone();
        let connectors = Connectors::open(
            &root,
            Arc::new(move |chat| servers.resolved_mcp_servers(chat)),
        )?
        .with_plugins(
            Arc::new(move |chat| capabilities.resolved_plugins(chat)),
            Arc::new(move |call, request, cancel| {
                let worker = workers.clone();
                Box::pin(async move { worker.connector(&call, &request, &cancel).await })
            }),
        );
        let search = WebSearch::new(&search_config(profile)?)?;
        Ok(Self {
            extensions,
            plugins,
            connectors,
            search,
        })
    }

    pub(super) fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        self.extensions.skills().register(registry)?;
        self.connectors.register(registry)?;
        self.search.register(registry)
    }

    pub(super) async fn settings(
        &self,
        tools: &ToolRuntime,
        chat: &str,
        browser: bool,
    ) -> Result<Value> {
        let skills = self.extensions.skills();
        let owner = chat.to_owned();
        let search = self.search.clone();
        let (skills, status) = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>((skills.list(&owner)?, search.public_status()))
        })
        .await??;
        let search_available = status["providers"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["id"] == status["provider"] && r["available"] == true)
        });
        let mut items = Vec::new();
        for desc in tools.descriptors().iter().filter(|d| d["hidden"] != true) {
            let name = desc["alias"].as_str().context("unnamed tool")?;
            let available = match name {
                "browser" => browser,
                "web_search" => search_available,
                _ => true,
            };
            let mut spec = json!({"name":name,"category":desc["category_id"],"available":available,
                "description":desc["description"],"params":desc.get("params").cloned().unwrap_or_else(||json!({}))});
            for key in ["when", "avoid", "prefer_over", "annotations", "methods"] {
                if let Some(value) = desc.get(key) {
                    spec[key] = value.clone();
                }
            }
            items.push(spec);
        }
        Ok(json!({"type":"tools","items":items,"web_search":status,"skills":skills}))
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        let connectors = self.connectors.shutdown().await;
        self.plugins.shutdown().await;
        connectors
    }
}
