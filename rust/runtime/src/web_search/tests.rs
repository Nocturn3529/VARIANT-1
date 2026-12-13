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
