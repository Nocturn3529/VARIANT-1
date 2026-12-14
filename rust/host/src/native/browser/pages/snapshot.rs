use super::Request;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use variant1_runtime::display::text;

const INVALID: &str = "Browser view does not match the active page.";

struct Scope<'a> {
    chat: &'a str,
    session: &'a str,
    generation: u64,
    mode: &'a str,
    provider: Option<&'a str>,
}

pub(super) fn project(request: &Request<'_>, action: &str, view: &mut Value) -> Result<()> {
    let scope = Scope {
        chat: &request.call.chat_id,
        session: &request.session_id(),
        generation: request.generation,
        mode: request.kind(),
        provider: request
            .binding
            .as_ref()
            .and_then(|b| b.selection["cloud_provider"].as_str()),
    };
    scope.project(action, view)
}

fn url(value: &Value) -> String {
    let raw = value.as_str().unwrap_or_default();
    if raw == "about:blank" {
        return raw.into();
    }
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return String::new();
    }
    url.set_query(None);
    url.set_fragment(None);
    text(&Value::from(url.as_str()), 4000, false)
}

pub(super) fn viewport(raw: &Value) -> Value {
    let mut value = json!({});
    for key in ["width", "height", "visible_width", "visible_height"] {
        if let Some(n) = raw[key].as_u64() {
            value[key] = n.into();
        }
    }
    if let Some(scale) = raw["device_scale_factor"]
        .as_f64()
        .filter(|s| s.is_finite() && *s > 0.0)
    {
        value["device_scale_factor"] = scale.into();
    }
    if let Some(mode @ ("auto" | "fixed")) = raw["mode"].as_str() {
        value["mode"] = mode.into();
    }
    value
}

impl Scope<'_> {
    fn surface(&self) -> Result<&'static str> {
        Ok(match self.mode {
            "embedded" => "VARIANT-1 in-app browser",
            "managed" | "personal" => "managed external browser",
            "cdp" => "external browser attached through CDP",
            "cloud" => match self.provider {
                Some("browserbase") => "browserbase cloud browser",
                Some("browser-use") => "browser-use cloud browser",
                Some("firecrawl") => "firecrawl cloud browser",
                _ => "remote cloud browser",
            },
            _ => anyhow::bail!(INVALID),
        })
    }

    fn handle<'v>(&self, value: &'v Value, kind: &str, id: &str) -> Result<&'v Value> {
        let h = &value["$variant1_handle"];
        ensure!(
            h["service"] == "browser"
                && h["kind"] == kind
                && h["id"] == id
                && h["generation"] == self.generation
                && h["metadata"]["owner_chat_id"] == self.chat,
            INVALID
        );
        Ok(h)
    }

    fn project(&self, action: &str, view: &mut Value) -> Result<()> {
        let surface = self.surface()?;
        let row = &view["target"];
        let tab = view["tab_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context(INVALID)?;
        let page = self.handle(&view["page"], "page", tab)?;
        self.handle(&view["session"], "session", self.session)?;
        ensure!(
            view["ok"] == true
                && view["owner_chat_id"] == self.chat
                && row["owner_chat_id"] == self.chat
                && row["session_id"] == self.session
                && row["adapter_kind"] == self.mode
                && row["tab_id"] == tab
                && row["target_id"] == tab
                && page["metadata"]["session_id"] == self.session
                && page["metadata"]["document_epoch"] == row["document_epoch"],
            INVALID
        );
        let viewport = viewport(&row["viewport"]);
        let target = Value::from(tab);
        if view["schema"] == "variant1.browser-observation-result.v1" {
            let (snapshot, refs) = self.observation(view, row, tab, &viewport)?;
            view["snapshot"] = snapshot;
            view["element_refs"] = refs;
        } else {
            ensure!(view["schema"] == "variant1.browser-action-view.v1", INVALID);
            let mut result = json!({
                "schema":"variant1.browser-action-result.v1","action":action,"operation_id":null,
                "page":{"schema":"variant1.browser-page-ref.v1","session_id":self.session,
                    "target_id":tab,"generation":self.generation,"target_revision":page["revision"].as_u64(),
                    "document_epoch":row["document_epoch"].as_u64()},
                "viewport":viewport
            });
            for flag in ["shown", "applied"] {
                if let Some(value) = view[flag].as_bool() {
                    result[flag] = value.into();
                }
            }
            view["result"] = result;
        }
        view["operation_id"] = Value::Null;
        view["session_id"] = self.session.into();
        view["target_id"] = target;
        view["browser_kind"] = if self.mode == "embedded" {
            "embedded"
        } else {
            "managed"
        }
        .into();
        view["browser_mode"] = self.mode.into();
        view["surface"] = surface.into();
        view["viewport"] = viewport;
        Ok(())
    }

    fn observation(
        &self,
        view: &Value,
        row: &Value,
        tab: &str,
        viewport: &Value,
    ) -> Result<(Value, Value)> {
        ensure!(view["text"].is_string(), INVALID);
        let handles = view["elements"]
            .as_array()
            .filter(|v| v.len() <= 1000)
            .context(INVALID)?;
        let mut elements = Vec::with_capacity(handles.len());
        let mut refs = Vec::with_capacity(handles.len());
        let epoch = row["document_epoch"].as_u64();
        let mut revision = None;
        for item in handles {
            let m = &item["$variant1_handle"]["metadata"];
            let id = item["$variant1_handle"]["id"].as_str().context(INVALID)?;
            let (owner, reference) = super::super::elements::split(id)?;
            let h = self.handle(item, "element", id)?;
            let rev = h["revision"].as_u64().filter(|n| *n > 0).context(INVALID)?;
            ensure!(
                owner == tab
                    && m["backend_ref"] == reference
                    && revision.is_none_or(|old| old == rev)
                    && m["session_id"] == self.session
                    && m["target_id"] == tab
                    && m["tab_id"] == tab
                    && epoch.is_some_and(|v| v > 0
                        && m["document_epoch"] == v
                        && reference.starts_with(&format!("b{v}-"))),
                INVALID
            );
            revision = Some(rev);
            let actions = m["actions"].as_array().context(INVALID)?;
            ensure!(
                actions.iter().all(|a| matches!(
                    a.as_str(),
                    Some("click" | "keys" | "fill" | "select" | "hover")
                )),
                INVALID
            );
            let role = text(&m["role"], 80, false);
            let name = text(&m["name"], 500, false);
            let mut element = json!({
                "backend_ref":reference,"role":role,"name":name,"disabled":m["disabled"] != false,
                "actions":actions,"input_type":text(&m["input_type"],64,false)
            });
            for flag in ["checked", "selected"] {
                if let Some(value) = m[flag].as_bool() {
                    element[flag] = value.into();
                }
            }
            elements.push(element);
            refs.push(json!({
                "schema":"variant1.browser-element-ref.v1","session_id":self.session,
                "target_id":tab,"generation":self.generation,"document_epoch":epoch,
                "observation_revision":rev,"backend_ref":reference,"role":role,"name":name
            }));
        }
        let snapshot = json!({
            "schema":"variant1.browser-observation.v1","observation_id":null,"session_id":self.session,
            "target_id":tab,"generation":self.generation,"document_epoch":epoch,"revision":revision,
            "title":text(&row["title"],500,false),"url":url(&row["url"]),
            "text_excerpt":text(&view["text"],200000,false),"elements":elements,"viewport":viewport
        });
        Ok((snapshot, Value::Array(refs)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAB: &str = "url:scope:1";

    fn scope(mode: &str) -> Scope<'_> {
        Scope {
            chat: "chat",
            session: if mode == "embedded" {
                "builtin:chat"
            } else {
                "external:42"
            },
            generation: 42,
            mode,
            provider: Some("browser-use"),
        }
    }

    fn handle(kind: &str, id: &str, metadata: Value) -> Value {
        json!({"$variant1_handle":{"service":"browser","kind":kind,"id":id,"generation":42,
            "revision":if kind=="element" {33} else {1},"metadata":metadata,"_dispatch":"private"}})
    }

    fn view(scope: &Scope<'_>) -> Value {
        let row = json!({"tab_id":TAB,"target_id":TAB,"owner_chat_id":"chat","session_id":scope.session,
            "adapter_kind":scope.mode,"document_epoch":12,"title":"Fixture","url":"https://site.invalid/page?token=private#private",
            "viewport":{"width":800,"height":480,"mode":"fixed","debug":"private"},"image":"private"});
        json!({"schema":"variant1.browser-action-view.v1","ok":true,"tab_id":TAB,"owner_chat_id":"chat",
            "session":handle("session",scope.session,json!({"owner_chat_id":"chat"})),
            "page":handle("page",TAB,row.clone()),"target":row,"image":"private","value":"private"})
    }

    fn observed() -> Value {
        let scope = scope("embedded");
        let mut v = view(&scope);
        v["schema"] = "variant1.browser-observation-result.v1".into();
        v["text"] = "Welcome Δ password=private".into();
        v["elements"] = json!([handle(
            "element",
            "url:scope:1:b12-2",
            json!({"tab_id":TAB,"target_id":TAB,"session_id":scope.session,"owner_chat_id":"chat",
                "document_epoch":12,"backend_ref":"b12-2","role":"textbox","name":"Search",
                "actions":["fill","keys"],"disabled":false,"value":"private","text":"private"})
        )]);
        v
    }

    #[test]
    fn observation_preview_preserves_handle_order_and_excludes_private_fields() {
        let mut v = observed();
        let mut second = v["elements"][0].clone();
        second["$variant1_handle"]["id"] = "url:scope:1:b12-3".into();
        second["$variant1_handle"]["metadata"]["backend_ref"] = "b12-3".into();
        v["elements"].as_array_mut().unwrap().push(second);
        let handles = v["elements"].clone();
        scope("embedded").project("read", &mut v).unwrap();
        let snapshot = &v["snapshot"];
        assert_eq!(v["elements"], handles);
        assert_eq!(v["surface"], "VARIANT-1 in-app browser");
        assert_eq!(snapshot["title"], "Fixture");
        assert_eq!(snapshot["text_excerpt"], "Welcome Δ [credential redacted]");
        assert_eq!(snapshot["url"], "https://site.invalid/page");
        assert_eq!(snapshot["revision"], 33);
        assert_eq!(snapshot["elements"][0]["name"], "Search");
        assert_eq!(snapshot["elements"][1]["backend_ref"], "b12-3");
        assert_eq!(v["element_refs"][1]["backend_ref"], "b12-3");
        assert_eq!(v["element_refs"][0]["observation_revision"], 33);
        assert_eq!(v["viewport"]["width"], 800);
        assert!(v["operation_id"].is_null() && snapshot["observation_id"].is_null());
        for key in ["snapshot", "element_refs", "viewport"] {
            assert!(!v[key].to_string().contains("private"));
        }
    }

    #[test]
    fn foreign_or_stale_handles_cannot_project_content() {
        for path in [
            "/owner_chat_id",
            "/target/session_id",
            "/target/owner_chat_id",
            "/page/$variant1_handle/generation",
            "/session/$variant1_handle/id",
            "/elements/0/$variant1_handle/metadata/document_epoch",
            "/elements/0/$variant1_handle/metadata/owner_chat_id",
            "/elements/0/$variant1_handle/metadata/backend_ref",
            "/elements/0/$variant1_handle/id",
        ] {
            let mut v = observed();
            *v.pointer_mut(path).unwrap() = "private".into();
            let err = scope("embedded").project("read", &mut v).unwrap_err();
            assert!(!err.to_string().contains("private"));
            assert!(v.get("snapshot").is_none());
        }
    }

    #[test]
    fn external_action_only_projects_the_confirmed_scope_and_flags() {
        for mode in ["managed", "personal", "cdp", "cloud"] {
            let scope = scope(mode);
            let mut v = view(&scope);
            v["shown"] = false.into();
            scope.project("show", &mut v).unwrap();
            assert_eq!(v["browser_mode"], mode);
            assert_eq!(v["browser_kind"], "managed");
            assert_eq!(v["target_id"], TAB);
            assert_eq!(v["result"]["action"], "show");
            assert_eq!(v["result"]["shown"], false);
            assert_eq!(v["result"]["page"]["session_id"], "external:42");
            assert!(!v["result"].to_string().contains("private"));
            assert!(v.get("snapshot").is_none());
        }
    }

    #[test]
    fn empty_observation_avoids_fabricating_ids_or_copying_credentials() {
        let mut v = observed();
        v["elements"] = json!([]);
        v["target"]["viewport"] = Value::Null;
        v["target"]["url"] = "https://user:private@site.invalid/".into();
        scope("embedded").project("read", &mut v).unwrap();
        assert_eq!(v["snapshot"]["elements"], json!([]));
        assert_eq!(v["snapshot"]["url"], "");
        assert_eq!(v["viewport"], json!({}));
        assert!(v["snapshot"]["revision"].is_null());
    }
}
