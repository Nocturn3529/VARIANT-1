use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DDG: &str = r#"<html><div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.test%2Fwatch%3Fv%3D1%26utm_source%3Dddg">A <em>title</em></a><div class="result__snippet">short</div></div>
<a class="result__a" href="https://example.test/watch?v=2">Two</a><a class="result__a" href="https://example.test/watch?v=3">Three</a></html>"#;
const RSS: &str = r#"<rss><channel><item><title>B title</title><link>https://example.test/watch?v=1#extra</link><description><![CDATA[<b>more</b> detailed snippet]]></description></item>
<item><title>Other</title><link>https://other.test/article</link><description>Something else.</description></item></channel></rss>"#;

async fn fixture(ddg: &'static str, bing: &'static str) -> Result<(WebSearch, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let mut search =
        WebSearch::new(&json!({"provider":"variant1","variant1":{"engines":"DDG, bing, ddg"}}))?;
    let settings = Arc::get_mut(&mut search.settings).unwrap();
    settings.ddg = Url::parse(&format!("{base}/ddg"))?;
    settings.bing = Url::parse(&format!("{base}/bing"))?;
    let count = Arc::new(AtomicUsize::default());
    let hits = count.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut bytes = [0; 4096];
            let n = stream.read(&mut bytes).await.unwrap();
            let head = String::from_utf8_lossy(&bytes[..n]);
            let rec = hits.fetch_add(1, Ordering::Relaxed);
            let mut status = 200;
            let body = if head.starts_with("POST /ddg ") {
                if ddg == "retry" {
                    if rec == 0 {
                        status = 503;
                    }
                    DDG
                } else {
                    ddg
                }
            } else {
                assert!(head.starts_with("GET /bing?q="));
                bing
            };
            tokio::time::sleep(Duration::from_millis(20)).await;
            let reply = format!(
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    Ok((search, count))
}

#[tokio::test]
async fn engine_provenance_url_identity_and_cache_coalescing_survive_parallel_requests(
) -> Result<()> {
    let (search, count) = fixture(DDG, RSS).await?;
    let (a, b) = tokio::join!(
        search.search("Example query", 3),
        search.search("example   query", 3)
    );
    let first = a?;
    let second = b?;
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(first["results"], second["results"]);
    assert_ne!(
        first["metadata"]["coalesced"],
        second["metadata"]["coalesced"]
    );
    let rows = &first["results"];
    assert_eq!(rows[0]["title"], "A title");
    assert_eq!(rows[0]["snippet"], "more detailed snippet");
    assert_eq!(rows[0]["engines"], json!(["ddg", "bing"]));
    assert_eq!(rows[1]["url"], "https://example.test/watch?v=2");
    assert_eq!(rows[2]["url"], "https://other.test/article");
    let replay = search.search("EXAMPLE QUERY", 3).await?;
    assert_eq!(replay["metadata"]["cache_hit"], true);
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(search.public_status()["variant1"]["healthy_engines"], 2);
    let status = search.public_status().to_string();
    assert!(!status.contains("example.test") && !status.contains("query"));
    Ok(())
}

#[tokio::test]
async fn blocked_engines_degrade_without_fallback_and_open_the_circuit() -> Result<()> {
    let (search, count) = fixture("<html>challenge-form</html>", RSS).await?;
    for term in ["one", "two", "three"] {
        let result = search.tool(&json!({"query":term})).await?;
        assert!(result
            .as_str()
            .unwrap()
            .contains("unavailable engines: ddg"));
        assert!(result.as_str().unwrap().contains("[sources: bing]"));
    }
    assert_eq!(count.load(Ordering::Relaxed), 5);
    assert_eq!(
        search.public_status()["variant1"]["engine_status"]["ddg"]["status"],
        "circuit_open"
    );
    let (failed, _) = fixture("captcha", "<html>bad</html>").await?;
    let err = failed.search("nothing", 5).await.unwrap_err().to_string();
    assert!(err.contains("all engines failed"));
    Ok(())
}

#[tokio::test]
async fn retry_only_transient_responses_on_the_same_engine() -> Result<()> {
    let (mut search, count) = fixture("retry", RSS).await?;
    Arc::get_mut(&mut search.settings).unwrap().engines = vec!["ddg"];
    let response = search.search("query", 5).await?;
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(response["metadata"]["outcomes"][0]["attempts"], 2);
    Ok(())
}

#[tokio::test]
async fn one_registered_tool_reloads_providers_and_never_reuses_prior_cached_results() -> Result<()>
{
    use crate::{
        broker::ToolRuntime,
        kernel::{CellRequest, KernelConfig, KernelManager},
    };
    let root = tempfile::tempdir()?;
    let manager = KernelManager::open(KernelConfig::packaged(
        &std::env::current_exe()?,
        root.path(),
        "search",
    )?)?;
    let mut registry = ToolRegistry::default();
    let control = WebSearchControl::new(WebSearch::new(&json!({}))?);
    control.register(&mut registry)?;
    assert!(control.register(&mut registry).is_err());
    let runtime = ToolRuntime::with_registry(root.path(), "search", &manager, registry)?;
    let mut cell = CellRequest {
        chat_id: "demo".into(),
        run_id: "run".into(),
        outer_tool_call_id: "outer".into(),
        execution_id: "cell".into(),
        generation: manager.generation("demo")?,
        cwd: root.path().to_owned(),
        namespace: json!({}),
        code: String::new(),
        timeout: None,
    };
    let handler = runtime.prepare(&mut cell, "explore")?;
    let mounted = cell.namespace["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["alias"] == "web_search")
        .context("search missing")?;
    let call = |id: &str| {
        let mut request = mounted.clone();
        request.as_object_mut().unwrap().extend(json!({
            "op":"invoke","generation":cell.generation,"execution_id":"cell","outer_tool_call_id":"outer",
            "request_id":id,"args":{"query":"fixture"}
        }).as_object().unwrap().clone());
        handler.invoke(request, Cancellation::default())
    };
    let (search, hits) = fixture(DDG, RSS).await?;
    assert_eq!(control.public_status()["provider"], "disabled");
    assert!(call("disabled").await?["error"]["message"]
        .as_str()
        .unwrap()
        .contains("disabled"));
    let editor = control.clone();
    editor.replace(search)?;
    assert_eq!(control.public_status()["provider"], "variant1");
    for id in ["first", "cached"] {
        let result = call(id).await?;
        assert_eq!(result["ok"], true, "{result}");
        assert!(result["result"].as_str().unwrap().contains("A title"));
    }
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    assert_eq!(control.public_status()["variant1"]["cache_hit"], true);
    let old = control.0.borrow().clone();
    editor.replace(old)?;
    assert_eq!(control.public_status()["variant1"]["checked"], false);
    assert_eq!(call("fresh").await?["ok"], true);
    assert_eq!(hits.load(Ordering::Relaxed), 4);
    editor.replace(WebSearch::new(&Value::Null)?)?;
    assert_eq!(call("again").await?["ok"], false);
    assert_eq!(hits.load(Ordering::Relaxed), 4);
    manager.shutdown().await?;
    runtime.shutdown()
}

#[tokio::test]
async fn replacement_cancels_queued_and_running_requests_before_returning_old_results() -> Result<()>
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let control = WebSearchControl::new(WebSearch::new(&json!({
        "provider":"searxng","searxng":{"base_url":endpoint}
    }))?);
    let request = || control.invoke(json!({"query":"fixture"}), Cancellation::default());
    let waiting = request();
    let running = tokio::spawn(request());
    let limit = Duration::from_secs(3);
    let (mut socket, _) = tokio::time::timeout(limit, listener.accept()).await??;
    let mut byte = [0; 1];
    tokio::time::timeout(limit, socket.read_exact(&mut byte)).await??;
    control.clone().replace(WebSearch::new(&json!({}))?)?;
    for result in [tokio::time::timeout(limit, running).await??, waiting.await] {
        assert!(result.unwrap_err().to_string().contains("cancelled"));
    }
    let _ = tokio::time::timeout(limit, socket.read_to_end(&mut Vec::new())).await?;
    assert!(request()
        .await
        .unwrap_err()
        .to_string()
        .contains("disabled"));
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(control
        .invoke(json!({}), cancelled)
        .await
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
    Ok(())
}

#[tokio::test]
async fn replacement_refreshes_only_selected_credentials_without_exposing_sensitive_details(
) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/private-path", listener.local_addr()?);
    let control = WebSearchControl::new(WebSearch::new(&json!({}))?);
    let hits = Arc::new(AtomicUsize::default());
    let count = hits.clone();
    let configured = WebSearch::new(&json!({
        "provider":"tavily","tavily":{"base_url":endpoint}
    }))?
    .with_credentials(Arc::new(move |name| {
        assert_eq!(format!("service-web-{name}"), "service-web-tavily");
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Some("test-secret".into()))
    }));
    control.replace(configured)?;
    let status = control.public_status();
    assert_eq!(status["tavily"]["has_api_key"], true);
    assert!(!status.to_string().contains("test-secret"));
    let request = || control.invoke(json!({"query":"fixture"}), Cancellation::default());
    let error = request().await.unwrap_err().to_string();
    assert!(
        error.contains("not authorized")
            && !error.contains("test-secret")
            && !error.contains("private-path")
    );
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    control.replace(
        WebSearch::new(&json!({"provider":"brave"}))?.with_credentials(Arc::new(|name| {
            assert_eq!(name, "brave-free");
            bail!("look-up-secret")
        })),
    )?;
    let status = control.public_status();
    assert_eq!(status["tavily"]["has_api_key"], false);
    assert_eq!(status["provider"], "brave-free");
    assert!(!status.to_string().contains("look-up-secret"));
    let error = request().await.unwrap_err();
    assert!(!format!("{error:#}").contains("look-up-secret"));
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    Ok(())
}

#[tokio::test]
async fn changing_credentials_during_lookup_abandons_the_request_before_dispatch() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (ready, mut started) = tokio::sync::mpsc::unbounded_channel();
    let (release, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let service = WebSearch::new(&json!({"provider":"tavily","tavily":{"base_url":base}}))?
        .with_credentials(Arc::new(move |_| {
            ready.send(())?;
            gate.lock().unwrap().recv_timeout(Duration::from_secs(5))?;
            Ok(None)
        }));
    let control = WebSearchControl::new(service);
    let task = tokio::spawn(control.invoke(json!({"query":"fixture"}), Cancellation::default()));
    let timeout = Duration::from_secs(2);
    tokio::time::timeout(timeout, started.recv())
        .await?
        .context("lookup did not begin")?;
    control.replace(WebSearch::new(&Value::Null)?)?;
    let settled = tokio::time::timeout(timeout, task).await;
    release.send(())?;
    assert!(settled??.unwrap_err().to_string().contains("cancelled"));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn url_unwrapping_is_host_specific_and_xml_entities_cannot_expand_external_content() {
    let encoded = URL_SAFE_NO_PAD.encode("https://example.test/item?q=demo");
    let real = parse::normalize(&format!("https://www.bing.com/ck/a?u=a1{encoded}")).unwrap();
    assert_eq!(real.as_str(), "https://example.test/item?q=demo");
    let fake = parse::normalize(&format!("https://notbing.com/ck/a?u=a1{encoded}")).unwrap();
    assert_eq!(fake.host_str(), Some("notbing.com"));
    assert!(parse::normalize("https://duckduckgo.com/l/?uddg=file%3A%2F%2Fprivate").is_none());
    assert!(parse::bing(
        "<!DOCTYPE rss [<!ENTITY secret SYSTEM 'file:///absent'>]><rss>&secret;</rss>",
        5
    )
    .is_err());
}
