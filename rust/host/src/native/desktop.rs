mod approval;
mod preview;
use super::{field, send, Native, Peer};
use anyhow::Result;
pub(super) use approval::computer;
use serde_json::{json, Value};

impl Native {
    pub(super) async fn desktop_status(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let request = field(msg, "request_id");
        let request_id: String = request.chars().take(200).collect();
        let ask = msg["type"] == "desktop:permissions:request";
        let mut reply = json!({"type":"desktop:status","request_id":request_id,"ok":false});
        if ask
            && (peer.pinned.is_some()
                || msg["user_initiated"] != true
                || request.is_empty()
                || msg["request_id"] != request_id
                || request.chars().any(char::is_control)
                || *self.stopping.borrow())
        {
            reply["error"] = json!({"code":"desktop_permission_denied","message":"Request permissions from the main window."});
            return send(&peer.out, reply).await;
        }
        let desktop = self.desktop.clone();
        let result = tokio::task::spawn_blocking(move || {
            let started = ask.then(|| desktop.request_permissions()).transpose()?;
            let mut status = desktop.status();
            if let Some(started) = started {
                status["permission_request"] = json!({"started":started});
            }
            Ok::<_, anyhow::Error>(status)
        })
        .await;
        if let Ok(Ok(Value::Object(fields))) = result {
            reply.as_object_mut().unwrap().extend(fields);
            reply["ok"] = true.into();
            if peer.pinned.is_some() {
                reply["can_request_permissions"] = false.into();
            }
        } else {
            reply["error"] = json!({"code":"desktop_status_failed","message":"Desktop permissions are unavailable."});
        }
        send(&peer.out, reply).await
    }
}
