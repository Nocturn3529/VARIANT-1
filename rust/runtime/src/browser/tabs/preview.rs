use super::{capture, field, settings, Tabs, Wire};
use anyhow::Result;
use serde_json::{json, Value};

fn stale() -> Value {
    json!({"ok":false,"code":"STALE_DOCUMENT","phase":"preview"})
}

impl Tabs {
    fn preview_target(&self, wire: &Wire, id: &str) -> Option<Value> {
        let tab = self.items.get(id)?;
        let page = wire.page(&tab.page)?;
        let doc = wire.managed_frame(&tab.page, &page.frame)?;
        let origin = settings::origin(&doc.url)?;
        Some(json!({"tab_id":id,"owner_chat_id":self.chat,
            "document_epoch":doc.epoch,"origin":origin}))
    }

    pub(super) async fn inspect(&self, wire: &mut Wire, cmd: &Value) -> Result<Value> {
        if self.options["mode"] != "managed" || cmd["owner_chat_id"] != self.chat || !wire.live() {
            return Ok(stale());
        }
        if cmd["action"] == "inspect_tabs" {
            let tabs = self
                .items
                .keys()
                .filter_map(|id| self.preview_target(wire, id))
                .collect::<Vec<_>>();
            return Ok(json!({"ok":true,"tabs":tabs}));
        }
        let id = field(cmd, "tab_id");
        let Some(target) = self.preview_target(wire, id) else {
            return Ok(stale());
        };
        if target["document_epoch"] != cmd["document_epoch"] || target["origin"] != cmd["origin"] {
            return Ok(stale());
        }
        let page = &self.items[id].page;
        let frame = wire.page(page).unwrap().frame.clone();
        if wire.call(&frame, "title", json!({})).await.is_err()
            || self.preview_target(wire, id).as_ref() != Some(&target)
        {
            return Ok(stale());
        }
        let mut reply = if cmd["action"] == "preview_tab" {
            let Ok(image) = capture(wire, page, 5000).await else {
                return Ok(stale());
            };
            if self.preview_target(wire, id).as_ref() != Some(&target) {
                return Ok(stale());
            }
            image
        } else {
            json!({})
        };
        reply["target"] = target;
        reply["ok"] = true.into();
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_omits_paths_credentials_and_non_web_documents() {
        for (address, expected) in [
            (
                "https://Example.org:443/p?q=v#fragment",
                "https://example.org",
            ),
            ("http://[::1]:123/test", "http://[::1]:123"),
        ] {
            assert_eq!(settings::origin(address).as_deref(), Some(expected));
        }
        for forbidden in [
            "file:///tmp/a",
            "about:blank",
            "data:,txt",
            "https://name@test.local/path",
            "https://bad%20name/test",
            "http://localhost/a%0A",
            "https://@example.org",
        ] {
            assert!(settings::origin(forbidden).is_none());
        }
    }
}
