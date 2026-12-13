use super::{digest, required, transport::Wire, Cancellation, MAX_FRAME};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};
use tokio::time::timeout;

pub(super) struct Session {
    wire: Wire,
    pub revoked: Cancellation,
    transport: String,
    subscriptions: std::collections::BTreeSet<String>,
    pub authority: String,
    server: String,
    generation: u64,
    revision: u64,
    capabilities: Value,
    catalog: BTreeMap<(String, String), Value>,
    sequence: u64,
}

impl Session {
    pub(super) async fn open(
        row: &Value,
        cwd: &Path,
        authority: String,
        generation: u64,
        revoked: Cancellation,
    ) -> Result<Self> {
        let mut wire = Wire::open(row, cwd).await?;
        let initialized = wire
            .rpc(
                1,
                "initialize",
                json!({
                    "protocolVersion":"2025-11-25","capabilities":{},
                    "clientInfo":{"name":"VARIANT-1","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?
            .context("MCP initialize unsupported")?;
        let version = required(&initialized, "protocolVersion")?;
        ensure!(
            matches!(
                version,
                "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05"
            ),
            "unsupported MCP version"
        );
        ensure!(
            initialized["capabilities"].is_object(),
            "invalid MCP capabilities"
        );
        wire.version(version)?;
        wire.notify("notifications/initialized", json!({})).await?;
        Ok(Self {
            wire,
            revoked,
            transport: row.get("descriptor").unwrap_or(row)["transport"]
                .as_str()
                .unwrap_or("stdio")
                .to_owned(),
            subscriptions: Default::default(),
            authority,
            server: required(row, "id")?.into(),
            generation,
            revision: 0,
            capabilities: initialized["capabilities"].clone(),
            catalog: BTreeMap::new(),
            sequence: 1,
        })
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn live(&self) -> bool {
        !self.revoked.is_cancelled() && self.wire.live()
    }

    pub(super) fn status(&self) -> Value {
        json!({"server_id":self.server,"status":if self.live(){"connected"}else{"disconnected"},
            "transport":self.transport,"generation":self.generation,"capability_revision":self.revision,
            "catalog_size":self.catalog.len(),"in_flight":0,"subscriptions":self.subscriptions,"oauth":"not_implemented"})
    }

    pub(super) async fn ping(&mut self) -> Result<()> {
        self.sequence += 1;
        self.wire
            .rpc(self.sequence, "ping", json!({}))
            .await?
            .context("MCP ping unsupported")?;
        Ok(())
    }

    pub(super) async fn refresh(&mut self) -> Result<()> {
        let mut catalog = BTreeMap::new();
        let mut bytes = 0;
        for (kind, method, field) in [
            ("tool", "tools/list", "tools"),
            ("resource", "resources/list", "resources"),
            (
                "resource_template",
                "resources/templates/list",
                "resourceTemplates",
            ),
            ("prompt", "prompts/list", "prompts"),
        ] {
            if !self.capabilities[method.split_once('/').unwrap().0].is_object() {
                continue;
            }
            let mut cursors = HashSet::new();
            let mut params = json!({});
            loop {
                self.sequence += 1;
                let Some(page) = self.wire.rpc(self.sequence, method, params).await? else {
                    break;
                };
                bytes += serde_json::to_vec(&page)?.len();
                ensure!(bytes <= MAX_FRAME, "MCP catalog too large");
                let entries = page[field].as_array().context("invalid MCP catalog")?;
                ensure!(
                    catalog.len() + entries.len() <= 20_000,
                    "too many MCP capabilities"
                );
                for entry in entries {
                    let name = match kind {
                        "resource" => required(entry, "uri")?,
                        "resource_template" => required(entry, "uriTemplate")
                            .or_else(|_| required(entry, "uri_template"))?,
                        _ => required(entry, "name")?,
                    };
                    ensure!(name.len() <= 4096, "MCP capability name too long");
                    let schema = entry
                        .get("inputSchema")
                        .or_else(|| entry.get("input_schema"))
                        .or_else(|| entry.get("arguments"))
                        .unwrap_or(entry);
                    let record = json!({"kind":kind,"name":name,"server_id":self.server,"descriptor":entry,"schema_digest":digest(schema.clone())?});
                    ensure!(
                        catalog
                            .insert((kind.to_owned(), name.to_owned()), record)
                            .is_none(),
                        "duplicate MCP capability"
                    );
                }
                let next = page.get("nextCursor").or_else(|| page.get("next_cursor"));
                if next.is_none_or(|value| value.is_null() || value == "") {
                    break;
                }
                let cursor = next.and_then(Value::as_str).context("invalid MCP cursor")?;
                ensure!(
                    cursor.len() <= 8192
                        && cursors.insert(cursor.to_owned())
                        && cursors.len() < 100,
                    "invalid MCP pagination"
                );
                params = json!({"cursor":cursor});
            }
        }
        if self.catalog != catalog {
            self.revision += 1;
            self.catalog = catalog;
        }
        Ok(())
    }

    fn leased(&self, row: &Value) -> Value {
        let mut row = row.clone();
        row["lease"] = json!({"server_id":self.server,"generation":self.generation,"capability_revision":self.revision,
            "kind":row["kind"],"name":row["name"],"schema_digest":row["schema_digest"]});
        row
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = Value> + '_ {
        self.catalog.values().map(|row| self.leased(row))
    }

    pub(super) fn find(&self, kind: &str, name: &str) -> Option<Value> {
        self.catalog
            .get(&(kind.to_owned(), name.to_owned()))
            .map(|row| self.leased(row))
    }

    pub(super) async fn restore_subscription(&mut self, uri: &str) -> Result<()> {
        self.sequence += 1;
        match self
            .wire
            .rpc(self.sequence, "resources/subscribe", json!({"uri":uri}))
            .await
        {
            Ok(Some(_)) => {
                self.subscriptions.insert(uri.to_owned());
            }
            Ok(None) => (),
            Err(error) if error.is::<super::transport::Rejected>() => (),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    pub(super) async fn invoke(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let raw = self
            .wire
            .rpc(self.sequence, method, params.clone())
            .await?
            .context("MCP operation unsupported")?;
        if matches!(method, "resources/subscribe" | "resources/unsubscribe") {
            let uri = required(&params, "uri")?;
            if method == "resources/subscribe" {
                self.subscriptions.insert(uri.to_owned());
            } else {
                self.subscriptions.remove(uri);
            }
            return Ok(
                json!({"server_id":self.server,"uri":params["uri"],"subscribed":method=="resources/subscribe"}),
            );
        }
        preserve(raw)
    }

    pub(super) async fn cancel(&mut self) {
        let _ = timeout(
            Duration::from_millis(200),
            self.wire.notify(
                "notifications/cancelled",
                json!({"requestId":self.sequence,"reason":"cancelled"}),
            ),
        )
        .await;
    }

    pub(super) async fn close(self) {
        self.wire.close().await
    }
}

pub(super) fn operation(kind: &str) -> &'static str {
    match kind {
        "resource" | "resource_template" => "read_resource",
        "prompt" => "get_prompt",
        _ => "call",
    }
}

pub(super) fn invocation(row: &Value, args: &Value) -> Result<(&'static str, Value)> {
    let kind = required(row, "kind")?;
    let name = required(row, "name")?;
    let op = args
        .get("operation")
        .map(|_| required(args, "operation"))
        .transpose()?
        .unwrap_or(operation(kind));
    let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let supplied = arguments
        .as_object()
        .context("MCP arguments must be an object")?;
    match (kind, op) {
        ("tool", "call") => {
            let descriptor = &row["descriptor"];
            let schema = descriptor
                .get("inputSchema")
                .unwrap_or(&descriptor["input_schema"]);
            if let Some(names) = schema["required"].as_array() {
                for name in names.iter().filter_map(Value::as_str) {
                    ensure!(
                        supplied.contains_key(name),
                        "missing required MCP argument {name}"
                    );
                }
            }
            let additional = &schema["additionalProperties"];
            if let Some(fields) = schema["properties"].as_object() {
                if !additional.is_object()
                    && additional != true
                    && (!fields.is_empty() || additional == false)
                {
                    for name in supplied.keys() {
                        ensure!(fields.contains_key(name), "unknown MCP argument {name}");
                    }
                }
            }
            Ok(("tools/call", json!({"name":name,"arguments":arguments})))
        }
        ("prompt", "get_prompt") => Ok(("prompts/get", json!({"name":name,"arguments":arguments}))),
        ("resource" | "resource_template", "read_resource" | "subscribe" | "unsubscribe") => {
            ensure!(supplied.is_empty(), "MCP resources use their leased URI");
            let method = match op {
                "subscribe" => "resources/subscribe",
                "unsubscribe" => "resources/unsubscribe",
                _ => "resources/read",
            };
            Ok((method, json!({"uri":name})))
        }
        _ => bail!("operation does not match the MCP capability lease"),
    }
}

fn preserve(mut raw: Value) -> Result<Value> {
    let metadata = raw.as_object_mut().context("invalid MCP result")?;
    let mut content = match metadata.remove("content") {
        Some(Value::Array(items)) => items,
        None | Some(Value::Null) => vec![],
        _ => bail!("invalid MCP content"),
    };
    if let Some(Value::Array(items)) = metadata.remove("contents") {
        content.extend(
            items
                .into_iter()
                .map(|resource| json!({"type":"resource","resource":resource})),
        );
    }
    if let Some(Value::Array(messages)) = metadata.remove("messages") {
        for mut message in messages {
            let message_content = message
                .as_object_mut()
                .and_then(|message| message.remove("content"))
                .context("invalid MCP prompt message")?;
            let items = match message_content {
                Value::Array(items) => items,
                item => vec![item],
            };
            for mut item in items {
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("role").or_insert_with(|| message["role"].clone());
                    content.push(item)
                }
            }
        }
    }
    for item in &mut content {
        let block = item.as_object_mut().context("invalid MCP content block")?;
        if !block.contains_key("type") {
            let kind = if block.contains_key("text") {
                "text"
            } else if block.contains_key("data") {
                "image"
            } else if block.contains_key("resource") {
                "resource"
            } else {
                ""
            };
            block.insert("type".into(), kind.into());
        }
        if let Some(mime) = block.remove("mime_type") {
            block.entry("mimeType").or_insert(mime);
        }
    }
    let structured = metadata
        .remove("structuredContent")
        .or_else(|| metadata.remove("structured_content"));
    let error = metadata
        .remove("isError")
        .or_else(|| metadata.remove("is_error"))
        .unwrap_or(json!(false));
    ensure!(error.is_boolean(), "invalid MCP error indicator");
    Ok(
        json!({"schema":"variant1.mcp-result.v2","content":content,"structured_content":structured,"is_error":error,"metadata":metadata}),
    )
}

pub(super) fn result_data(result: &Value) -> Value {
    let mut structured = &result["structured_content"];
    if structured
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("result"))
    {
        structured = &structured["result"];
    }
    let normalize = |s: &str| serde_json::from_str(s).unwrap_or_else(|_| json!(s));
    if let Some(text) = structured.as_str() {
        return normalize(text);
    }
    if !structured.is_null() {
        return structured.clone();
    }
    let texts = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>();
    match &texts[..] {
        [one] => normalize(one),
        [] => Value::Null,
        _ => json!(texts),
    }
}
