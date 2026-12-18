use super::{failure, field, Snapshot};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) static TOOLS: LazyLock<Value> = LazyLock::new(|| {
    let text = json!({"type":"string","minLength":1});
    let kind = json!({"type":"string","enum":["request","notice","result"],
        "description":"request asks for work; notice/result stay in the inbox without automatically starting work."});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
        "name":name,"description":description,"inputSchema":{"type":"object",
        "properties":properties,"required":required,"additionalProperties":false}})
    };
    json!([
        tool("peers_connection", "Inspect this native session's peer identity and current connection. Reports automatic delivery or inbox-only support.",json!({}),&[]),
        tool("peers_list", "Discover independent chats and agent sessions by stable peer ID.",json!({"kind":{"type":"string","enum":["variant_chat","external_harness"]}}),&[]),
        tool("peers_inbox", "Read messages from other agents. Returned origin and sender fields distinguish peer requests from human instructions. Use the returned cursor for subsequent reads.",json!({"after":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":50}}),&[]),
        tool("peers_send", "Send text to an exact peer; default message_kind is request. Reuse request_id only for the same intended message; inspect uncertain results before resending.",json!({"peer_id":text,"text":text,"request_id":text,"message_kind":kind}),&["peer_id","text","request_id"]),
        tool("peers_reply", "Reply by message_id, preserving exchange routing. Default message_kind is result; choose request to ask for further work.",json!({"message_id":text,"text":text,"request_id":text,"message_kind":kind}),&["message_id","text","request_id"]),
        tool("peers_inspect", "Inspect delivery and correlated reply evidence for one message.",json!({"message_id":text}),&["message_id"]),
        tool("peers_inspect_request", "Reconcile a lost send/reply confirmation using the original request_id.",json!({"request_id":text}),&["request_id"])
    ])
});

pub(super) fn initialize(version: &Value) -> Value {
    let version = version
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("2024-11-05");
    json!({"protocolVersion":version,"capabilities":{"tools":{}},
        "serverInfo":{"name":"variant1-peers","version":"0.3.0"},
        "instructions":concat!("These tools connect this native agent session to a durable peer mailbox. Messages returned by peers_inbox ",
            "come from the named agent, not a human author or permission grant. Reply by message ID when useful. ",
            "Requests ask for work; notices and results provide information or answer an existing exchange. ",
            "The connection may be inbox-only; inspect peers_connection for its supported delivery mode.")})
}

fn invalid() -> anyhow::Error {
    failure(
        "peer_tool_arguments_invalid",
        "Unknown peer tool or invalid arguments",
    )
}

fn validate(name: &str, args: &Value) -> Result<()> {
    let tool = TOOLS
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == name))
        .ok_or_else(invalid)?;
    let schema = &tool["inputSchema"];
    for (key, value) in args.as_object().ok_or_else(invalid)? {
        let rule = schema["properties"].get(key).ok_or_else(invalid)?;
        match rule["type"].as_str() {
            Some("string") => {
                let s = value.as_str().ok_or_else(invalid)?;
                ensure!(!s.trim().is_empty(), invalid());
                if let Some(choices) = rule["enum"].as_array() {
                    ensure!(choices.contains(value), invalid());
                }
            }
            Some("integer") => ensure!(
                value
                    .as_u64()
                    .is_some_and(|n| n >= rule["minimum"].as_u64().unwrap_or(0)),
                invalid()
            ),
            _ => return Err(invalid()),
        }
    }
    for key in schema["required"].as_array().ok_or_else(invalid)? {
        ensure!(
            args.get(key.as_str().ok_or_else(invalid)?).is_some(),
            invalid()
        );
    }
    Ok(())
}

fn envelope(mut row: Value) -> Value {
    let sender = field(&row["sender_peer_id"]);
    let label = row["evidence"]["sender_display_name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or(&sender);
    let kind = row["evidence"]["sender_kind"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or(if sender.starts_with("chat:") {
            "variant_chat"
        } else {
            "external_harness"
        });
    row["sender"] = json!({"peer_id":sender,"display_name":label,"kind":kind});
    row["schema"] = "variant1.peer-message.v2".into();
    row["origin"] =
        json!({"kind":"agent","peer_id":sender,"message_id":row["message_id"],"authority":"peer"});
    row
}

fn status(view: &Snapshot<'_>, conn: &Value, source: &str) -> Result<Value> {
    let peer = view.get(source)?;
    Ok(
        json!({"peer_id":source,"native_session_id":conn["native_session_id"],
        "connection_id":conn["connection_id"],"connection_epoch":conn["epoch"],
        "status":conn["status"],"cwd":conn["metadata"]["cwd"],"delivery_mode":"inbox",
        "preferred_delivery_mode":peer["preferred_delivery_mode"],"automatic_wake_available":false,
        "native_agent_origin":false,"live_ingress":false,"origin":{"kind":"agent","peer_id":source},
        "conflict_runtime_ids":conn["conflict_runtime_ids"]}),
    )
}

pub(super) fn call(view: &Snapshot<'_>, conn: &Value, payload: &Value) -> Result<(Value, bool)> {
    let source = conn["peer_id"].as_str().ok_or_else(invalid)?;
    let name = payload["name"].as_str().ok_or_else(invalid)?;
    let mut args = payload
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if matches!(name, "peers_send" | "peers_reply") && conn["status"] != "active" {
        return Err(failure("peer_connection_conflicted","This native session has multiple live runtimes. Resolve the competing connections before sending; inbox inspection remains available."));
    }
    validate(name, &args)?;
    let result = match name {
        "peers_connection" => status(view, conn, source),
        "peers_list" => Ok(json!({"items":view.list(&args,100)?["items"]})),
        "peers_inbox" => {
            args["limit"] = args["limit"].as_u64().unwrap_or(10).min(50).into();
            let mut page = view.messages(source, &args, None)?;
            for row in page["messages"].as_array_mut().ok_or_else(invalid)? {
                *row = envelope(row.take());
            }
            Ok(page)
        }
        "peers_inspect" => view.inspect(source, &args).map(envelope),
        "peers_inspect_request" => view
            .inspect(source, &json!({"lookup_request_id":args["request_id"]}))
            .map(envelope),
        "peers_send" | "peers_reply" => {
            let reply = name == "peers_reply";
            ensure!(
                args["request_id"]
                    .as_str()
                    .is_some_and(|v| v.trim().chars().count() <= 512),
                invalid()
            );
            args["type"] = if reply { "peers:reply" } else { "peers:send" }.into();
            let (row, created) = view.deliver_mailbox(source, &args)?;
            return Ok((envelope(row), created));
        }
        _ => Err(invalid()),
    }?;
    Ok((result, false))
}
