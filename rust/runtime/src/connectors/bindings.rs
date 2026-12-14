use super::{canonical, protocol, required, Connectors, ToolCall};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub fn descriptor() -> Value {
    json!({
        "alias":"connectors","category_id":"operate",
        "schema_revision":"variant1.connectors.v2","handler_revision":"variant1.connectors-handler.v4",
        "description":"Search available MCP capabilities and immutable plugin packages for bound callable handles.",
        "effect_class":"read",
        "methods":[{"name":"search","signature":"search(query=None, kind=None, server_id=None, limit=None)","effect_class":"read",
            "description":"Search live MCP capabilities and callable plugin contributions.",
            "params":{"query":{"type":"string"},"kind":{"type":"string"},"server_id":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":500}}}]
    })
}

fn mcp_methods(kind: &str) -> Value {
    json!([
        {"name":"schema","description":"Inspect the exact live lease or get a replacement after a catalog change.","params":[],"returns":"dict"},
        {"name":"invoke","description":"Use the exact argument names from the matching schema. Operations are call, read_resource, get_prompt, subscribe, unsubscribe. Set conclude=True for the final authoritative effect.",
            "params":[
                {"name":"arguments","type":"object","required":false},
                {"name":"operation","type":"string","required":false,"default":protocol::operation(kind)},
                {"name":"request_id","type":"string","required":false},
                {"name":"raise_on_error","type":"bool","required":false,"default":true},
                {"name":"conclude","type":"bool","required":false,"default":false}
            ],"returns":"dict"},
        {"name":"cancel","description":"Cancel an active request on this lease in this cell.","control":true,"params":[{"name":"request_id","type":"string","required":true}],"returns":"bool"}
    ])
}

fn plugin_methods() -> Value {
    json!([
        {"name":"inspect","description":"Inspect this immutable plugin package and contributions.","params":[],"returns":"dict"},
        {"name":"invoke","description":"Invoke one contribution. Set conclude=True for the final authoritative effect.",
            "params":[
                {"name":"contribution_id","type":"string","required":true},
                {"name":"arguments","type":"object","required":false},
                {"name":"request_id","type":"string","required":false},
                {"name":"idempotency_key","type":"string","required":false},
                {"name":"deadline_ms","type":"integer","required":false},
                {"name":"conclude","type":"bool","required":false,"default":false}
            ],"returns":"any"},
        {"name":"read_resource","description":"Read one immutable resource.",
            "params":[{"name":"contribution_id","type":"string","required":true},{"name":"resource","type":"string","required":true}],"returns":"any"}
    ])
}

pub(super) fn scope(call: &ToolCall) -> Value {
    json!({"chat_id":call.chat_id,"owner":call.owner,"cwd":call.cwd,"generation":call.generation,"workspace_revision":call.workspace_revision})
}

fn revision(digest: &str) -> u32 {
    u32::from_be_bytes(Sha256::digest(digest.as_bytes())[..4].try_into().unwrap())
}

fn description(row: &Value) -> String {
    row["descriptor"]["description"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(2000)
        .collect()
}

pub(super) fn compact(row: &Value) -> Value {
    let mut desc = json!({"name":row["name"],"description":description(row)});
    let descriptor = &row["descriptor"];
    if let Some(schema) = descriptor
        .get("inputSchema")
        .or_else(|| descriptor.get("input_schema"))
        .filter(|s| s.is_object())
    {
        desc["inputSchema"] = schema.clone();
    }
    json!({"kind":row["kind"],"name":row["name"],"server_id":row["server_id"],"descriptor":desc,"lease":row["lease"]})
}

impl Connectors {
    fn mac(&self, call: &ToolCall, kind: &str, payload: &Value) -> Result<Hmac<Sha256>> {
        let mut signer = Hmac::<Sha256>::new_from_slice(&self.inner.key)?;
        signer.update(&canonical(json!([
            "connectors",
            scope(call),
            kind,
            payload
        ]))?);
        Ok(signer)
    }

    fn encode(&self, call: &ToolCall, kind: &str, mut payload: Value) -> Result<String> {
        let tag = self.mac(call, kind, &payload)?.finalize().into_bytes();
        payload["_binding"] = json!(URL_SAFE_NO_PAD.encode(tag));
        let encoded = URL_SAFE_NO_PAD.encode(canonical(payload)?);
        ensure!(encoded.len() <= 16_384, "connector handle too large");
        Ok(encoded)
    }

    pub(super) fn verify(&self, call: &ToolCall) -> Result<Value> {
        let handle = &call.args["handle"];
        ensure!(
            call.alias == "remote_handle_dispatch" && handle["service"] == "connectors",
            "invalid connector route"
        );
        let kind = required(handle, "kind")?;
        let encoded = required(handle, "id")?;
        ensure!(encoded.len() <= 16_384, "connector handle too large");
        let mut payload: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
        let tag = URL_SAFE_NO_PAD.decode(required(&payload, "_binding")?)?;
        payload
            .as_object_mut()
            .context("invalid connector identity")?
            .remove("_binding");
        self.mac(call, kind, &payload)?
            .verify_slice(&tag)
            .map_err(|_| anyhow::anyhow!("invalid connector scope"))?;
        match kind {
            "mcp" => ensure!(
                handle["generation"] == payload["generation"]
                    && handle["revision"] == payload["capability_revision"],
                "invalid MCP lease"
            ),
            "plugin" => ensure!(
                handle["generation"] == 1
                    && handle["revision"] == revision(required(&payload, "package_digest")?),
                "invalid plugin identity"
            ),
            _ => anyhow::bail!("unknown connector kind"),
        }
        Ok(payload)
    }

    pub(super) fn handle(&self, call: &ToolCall, row: &Value, included: bool) -> Result<Value> {
        let lease = &row["lease"];
        let kind = required(lease, "kind")?;
        let id = self.encode(call, "mcp", lease.clone())?;
        let hint = if included {
            "Use the exact schema included beside this handle."
        } else {
            "Call this handle's schema() before invoking it."
        };
        Ok(json!({"$variant1_handle":{
            "service":"connectors","kind":"mcp","id":id,"generation":lease["generation"],"revision":lease["capability_revision"],
            "metadata":{"server_id":lease["server_id"],"capability_kind":kind,"name":lease["name"],"description":description(row),"cell_origin":call.origin,"schema_included":included,"usage_hint":hint},
            "_dispatch":call.dispatch,"methods":{"schema":"variant1.remote-handle-methods.v1","items":mcp_methods(kind)}
        }}))
    }

    pub(super) fn replacement(&self, call: &ToolCall, row: &Value) -> Result<Value> {
        let handle = self.handle(call, row, true)?;
        let mut schema = compact(row);
        if call.args["method"] == "schema" {
            schema["refreshed"] = true.into();
            schema["replacement_handle"] = handle;
            return Ok(schema);
        }
        let mut metadata = json!({
            "projection":"mcp-stale-handle-v1",
            "code":"stale_mcp_handle",
            "message":"Use the replacement handle and schema.",
            "replacement":{"handle":handle,"schema":schema}
        });
        pack(&mut metadata);
        if serde_json::to_vec(&metadata)?.len() > super::MAX_REPLACEMENT_BYTES {
            return Err(super::stale());
        }
        call.set_receipt_metadata(metadata)?;
        Err(super::err(
            "stale_mcp_handle",
            "MCP lease changed. Use the replacement handle and schema in the error receipt's result_metadata, or call schema().",
        ))
    }

    pub(super) fn plugin_handle(&self, call: &ToolCall, row: &Value) -> Result<Value> {
        let package = required(row, "package_id")?;
        let digest = required(row, "package_digest")?;
        let payload = json!({"package_id":package,"package_digest":digest});
        let id = self.encode(call, "plugin", payload)?;
        Ok(json!({"$variant1_handle":{
            "service":"connectors","kind":"plugin","id":id,"generation":1,"revision":revision(digest),
            "metadata":{"package_id":package,"name":row["name"].as_str().unwrap_or(package),"version":row["version"],"contribution_count":row["contribution_count"].as_u64().unwrap_or(0),"cell_origin":call.origin},
            "_dispatch":call.dispatch,"methods":{"schema":"variant1.remote-handle-methods.v1","items":plugin_methods()}
        }}))
    }
}

pub(super) fn conclude(call: &ToolCall, value: &Value, mcp: bool) -> Result<()> {
    let output = if mcp {
        protocol::result_data(value)
    } else {
        value.clone()
    };
    let mut text = json!({"ok":true,"result":output}).to_string();
    if text.chars().count() > 4000 {
        text=json!({"ok":true,"result":"Invocation completed. Full result remains in Python and its receipt."}).to_string();
    }
    let projection = if mcp {
        "mcp-result-v2"
    } else {
        "plugin-result-v2"
    };
    call.conclude_connector(projection, text)
}

pub(super) fn pack(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(pack),
        Value::Object(map) => {
            map.values_mut().for_each(pack);
            if map.len() == 1
                && (map.contains_key("$variant1_bytes") || map.contains_key("$variant1_literal"))
            {
                *value = json!({"$variant1_literal":value.take()})
            }
        }
        _ => {}
    }
}
