use super::*;
use crate::broker::{ToolCall, ToolRegistry};
use tokio::task::spawn_blocking;

fn handle(view: &View, dispatch: &Value) -> Result<Value> {
    let methods: Value = serde_json::from_str(include_str!("methods.json"))?;
    let child = (!view.child.is_empty()).then_some(&view.child);
    Ok(
        json!({"$variant1_handle":{"service":"context","kind":"view","id":view.id,"generation":1,"revision":1,
        "_dispatch":dispatch,"metadata":{"chat_id":view.chat,"source_chat_id":view.source,"child_id":child,"frozen":true},
        "methods":{"schema":"variant1.remote-handle-methods.v1","items":methods}}}),
    )
}

fn fields(args: &Value, allowed: &[&str]) -> Result<()> {
    ensure!(
        args.as_object()
            .is_some_and(|obj| obj.keys().all(|name| allowed.contains(&name.as_str()))),
        "unexpected context arguments"
    );
    Ok(())
}

impl SessionContext {
    pub fn register(&self, registry: &mut ToolRegistry) -> Result<()> {
        let active = self.clone();
        registry.register_session(false,vec![json!({"name":"context","signature":"context(child_id='', view_id='')",
            "description":"Capture committed messages and retained cells in this chat or an owned child, or reopen a frozen view. Use status, read, search, expand and refresh on the handle.",
            "effect_class":"read","params":{"child_id":{"type":"string","default":""},"view_id":{"type":"string","default":""}}})],
            move|call,cancel|Box::pin(invoke(active.clone(),call,cancel)))?;
        let active = self.clone();
        registry.register_handles(
            "context",
            move |call, cancel| Box::pin(invoke(active.clone(), call, cancel)),
            |_| false,
        )
    }
}

async fn invoke(ctx: SessionContext, call: ToolCall, cancel: Cancellation) -> Result<Value> {
    spawn_blocking(move || {
        ensure!(
            call.owner["scope"]["chat_id"] == call.chat_id
                && call.owner["scope"]["kernel_generation"] == call.generation
                && !call.run_id.is_empty(),
            "invalid context caller"
        );
        let child_kernel = call.chat_id.starts_with("childchat_");
        let surface = if child_kernel {
            "child_kernel"
        } else {
            "kernel"
        };
        let access = Access {
            service: &ctx.0,
            caller: json!({"surface":surface,"chat_id":call.chat_id,"run_id":call.run_id,
            "generation":call.generation,"origin":call.origin,"scope":call.owner["scope"]}),
            cancel: &cancel,
        };
        access.check()?;
        let args = &call.args;
        if call.alias == "session" && args["operation"] == "context" {
            if child_kernel {
                fields(args, &["operation", "view_id"])?;
            } else {
                fields(args, &["operation", "view_id", "child_id"])?;
            }
            let child = text(args, "child_id", 512)?;
            let key = text(args, "view_id", 512)?;
            let view = if key.is_empty() {
                access.capture(child)?
            } else {
                ensure!(child.is_empty(), "select a child or reopen a view");
                access.view(key)?
            };
            return handle(&view, &call.dispatch);
        }
        let h = &args["handle"];
        ensure!(
            call.alias == "remote_handle_dispatch"
                && h["service"] == "context"
                && h["kind"] == "view"
                && h["generation"].as_u64() == Some(1)
                && h["revision"].as_u64() == Some(1)
                && h.as_object().is_some_and(|o| o.len() == 5)
                && args.as_object().is_some_and(|o| o.len() == 3),
            "invalid session context handle"
        );
        let method = id(args, "method")?;
        let params = &args["arguments"];
        fields(
            params,
            match method {
                "status" | "refresh" => &[],
                "read" => &["after", "cursor", "limit", "kind", "around", "before"],
                "search" => &["after", "cursor", "query", "limit", "kind"],
                "expand" => &["source_id", "offset", "max_chars", "part"],
                _ => bail!("unsupported context handle method"),
            },
        )?;
        let view = access.view(id(h, "id")?)?;
        if method == "refresh" {
            return handle(&access.capture(&view.child)?, &call.dispatch);
        }
        access.lookup(&view, method, params)
    })
    .await?
}
