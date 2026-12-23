use super::{
    field,
    profiles::Profile,
    protocol::{guid, Wire},
    settings,
};
use anyhow::{ensure, Context, Result};
use reqwest::{redirect::Policy, Client, Url};
use serde_json::{json, Value};
use std::time::Duration;

const ENDPOINT: &str = "Cannot verify the local browser endpoint.";

pub(super) fn milliseconds(options: &Value, key: &str) -> u64 {
    1000 * options[key].as_u64().unwrap_or(match key {
        "click_timeout_s" => 4,
        "navigation_timeout_s" => 30,
        _ => 10,
    })
}

fn local_websocket(base: &Url, endpoint: &str) -> Result<String> {
    let expected = settings::cdp_authority(base.as_str())?;
    ensure!(settings::cdp_authority(endpoint)? == expected, ENDPOINT);
    let mut url = Url::parse(endpoint).ok().context(ENDPOINT)?;
    ensure!(
        matches!(
            (base.scheme(), url.scheme()),
            ("http" | "ws", "ws") | ("https" | "wss", "wss")
        ),
        ENDPOINT
    );
    let id = url
        .path()
        .strip_prefix("/devtools/browser/")
        .context(ENDPOINT)?;
    ensure!(!id.is_empty() && !id.contains('/'), ENDPOINT);
    url.set_host(base.host_str()).ok().context(ENDPOINT)?;
    Ok(url.to_string())
}

pub(super) async fn cdp_endpoint(selection: &Value) -> Result<String> {
    let raw = field(selection, "cdp_url");
    settings::cdp_authority(raw)?;
    let mut url = Url::parse(raw).ok().context(ENDPOINT)?;
    if matches!(url.scheme(), "ws" | "wss") {
        return local_websocket(&url, raw);
    }
    let suffix = format!("{}/json/version/", url.path().trim_end_matches('/'));
    url.set_path(&suffix);
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(milliseconds(
            selection,
            "command_timeout_s",
        )))
        .build()?;
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .ok()
        .context(ENDPOINT)?;
    ensure!(response.status().as_u16() == 200, ENDPOINT);
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.ok().context(ENDPOINT)? {
        ensure!(bytes.len() + chunk.len() <= 65536, ENDPOINT);
        bytes.extend_from_slice(&chunk);
    }
    let doc = variant1_kernel_supervisor::bridge::parse_payload(&bytes)
        .ok()
        .context(ENDPOINT)?;
    local_websocket(&url, field(&doc, "webSocketDebuggerUrl"))
}

pub(super) async fn attach(
    wire: &mut Wire,
    chromium: &str,
    endpoint: &str,
    options: &Value,
) -> Result<bool> {
    let response = wire
        .call(
            chromium,
            "connectOverCDP",
            json!({"endpointURL":endpoint,
        "timeout":milliseconds(options,"command_timeout_s"),"isLocal":false,"noDefaults":true}),
        )
        .await?;
    let (context, owned) = if response.get("defaultContext").is_some() {
        (guid(&response["defaultContext"])?, false)
    } else {
        let browser = guid(&response["browser"])?;
        let value = wire
            .call(
                &browser,
                "newContext",
                json!({"selectorEngines":[],"acceptDownloads":"deny",
            "serviceWorkers":"block"}),
            )
            .await?;
        (guid(&value["context"])?, true)
    };
    wire.bind(context).await?;
    Ok(owned)
}

pub(super) async fn launch(
    wire: &mut Wire,
    chromium: &str,
    profile: &Profile,
    options: &Value,
    local_only: bool,
) -> Result<()> {
    settings::normalize(options)?;
    let mut args = vec![
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-sync",
        "--no-default-browser-check",
        "--no-first-run",
    ];
    if options["mode"] == "personal" {
        args.push("--profile-directory=Default");
    }
    if local_only {
        args.push("--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost");
        args.push("--no-proxy-server");
    }
    let mut params = json!({"userDataDir":profile.data,"headless":options["headed"]==false,
        "args":args,"selectorEngines":[],"timeout":milliseconds(options,"command_timeout_s"),
        "acceptDownloads":if wire.downloads_enabled() && options["mode"]=="managed" {"accept"}else{"deny"}});
    if options["allow_private_urls"] == false || local_only {
        params["serviceWorkers"] = json!("block");
    }
    if wire.downloads_enabled() && options["mode"] == "managed" {
        params["tracesDir"] = wire.trace_directory()?;
    }
    if let Some(dir) = &profile.recording {
        params["recordVideo"] = json!({"dir":dir.path});
    }
    if let Some(executable) = options.get("executable_path") {
        params["executablePath"] = executable.clone();
    }
    #[cfg(windows)]
    if let Some(executable) = &wire.driver.chromium {
        params["executablePath"] = json!(executable);
    }
    let reply = wire
        .call(chromium, "launchPersistentContext", params)
        .await?;
    wire.bind(guid(&reply["context"])?).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovered_socket_stays_on_the_selected_loopback_authority() {
        let base = Url::parse("http://127.0.0.1:9222/json/version/").unwrap();
        assert_eq!(
            local_websocket(&base, "ws://localhost:9222/devtools/browser/id").unwrap(),
            "ws://127.0.0.1:9222/devtools/browser/id"
        );
        for other in [
            "ws://127.0.0.1:9223/devtools/browser/id",
            "ws://127.0.0.1:9222/devtools/page/id",
            "ws://example.org:9222/devtools/browser/id",
            "wss://localhost:9222/devtools/browser/id",
            "ws://user:password@localhost:9222/devtools/browser/id",
        ] {
            assert!(local_websocket(&base, other).is_err());
        }
    }
}
