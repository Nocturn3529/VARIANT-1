use super::{catalog::Catalog, web::Web};
use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use variant1_runtime::bridge::InvokeFuture;
use variant1_runtime::broker::{ToolRegistry, ToolRuntime};
use variant1_runtime::connectors::Connectors;
use variant1_runtime::extensions::{Extensions, PluginWorkers};

pub(super) struct Integrations {
    trial: bool,
    pub(super) extensions: Extensions,
    pub(super) plugins: PluginWorkers,
    pub(super) connectors: Connectors,
    pub(super) grants: super::mcp::Grants,
    pub(super) search: Web,
}

impl Integrations {
    pub(super) fn open(
        profile: &Path,
        version: &str,
        executable: &str,
        packaged: bool,
        catalog: &Catalog,
        service_key: Option<&Path>,
        trial: bool,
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
        let grants = super::mcp::Grants::default();
        let lookup = grants.clone();
        let connectors = Connectors::open(
            &root,
            Arc::new(move |chat| servers.resolved_mcp_servers(chat)),
        )?
        .with_registry(
            variant1_runtime::mcp_registry::McpRegistry::open(&root)?
                .with_credentials(Arc::new(move |request| lookup.resolve(request))),
        )?
        .with_plugins(
            Arc::new(move |chat| capabilities.resolved_plugins(chat)),
            Arc::new(move |call, request, cancel| {
                let worker = workers.clone();
                Box::pin(async move { worker.connector(&call, &request, &cancel).await })
            }),
        );
        let search = Web::open(profile, catalog, service_key)?;
        Ok(Self {
            trial,
            extensions,
            plugins,
            connectors,
            grants,
            search,
        })
    }

    pub(super) fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        self.extensions.skills().register(registry)?;
        if self.trial {
            let blocked = |_, _| -> InvokeFuture {
                Box::pin(async { anyhow::bail!("Connectors are unavailable in a trial profile.") })
            };
            registry.register(variant1_runtime::connectors::descriptor(), blocked)?;
            registry.register_handles("connectors", blocked, |_| false)?;
        } else {
            self.connectors.register(registry)?;
        }
        self.search.register(registry)
    }

    pub(super) async fn settings(
        &self,
        tools: &ToolRuntime,
        chat: &str,
        browser: super::Browser,
        patch_review: bool,
        desktop_review: bool,
    ) -> Result<Value> {
        let skills = self.extensions.skills();
        let owner = chat.to_owned();
        let search = self.search.clone();
        let runtime = tools.clone();
        let trial = self.trial;
        tokio::task::spawn_blocking(move || {
            let mut disabled = json!({});
            if trial {
                disabled["connectors"] = json!("trial_profile");
            }
            if !browser.available() {
                disabled["browser"] = json!("no_browser");
            }
            if !patch_review {
                disabled["apply_patch"] = json!("approval_unavailable");
            }
            if !desktop_review {
                disabled["computer"] = json!("approval_unavailable");
            }
            runtime.tools_state(
                &owner,
                Value::Array(skills.list(&owner)?),
                search.public_status(),
                &disabled,
            )
        })
        .await?
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        self.grants.clear();
        let connectors = self.connectors.shutdown().await;
        self.plugins.shutdown().await;
        connectors
    }
}
