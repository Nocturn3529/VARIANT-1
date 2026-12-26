//! A manual metadata lookup only. The application never downloads installers.
use super::{send, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::Semaphore;

const LATEST: &str = "https://api.github.com/repos/Nocturn3529/VARIANT-1/releases/latest";
const LIMIT: usize = 512 * 1024;
static IN_FLIGHT: Semaphore = Semaphore::const_new(1);

fn release_version(body: &[u8]) -> Option<String> {
    if body.len() > LIMIT {
        return None;
    }
    let release: Value = serde_json::from_slice(body).ok()?;
    if release["draft"] != false || release["prerelease"] != false {
        return None;
    }
    let tag = release["tag_name"].as_str()?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    (version.len() <= 128
        && version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)))
    .then(|| version.into())
}

async fn latest() -> Result<String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .user_agent("VARIANT-1-desktop")
        .build()?;
    let mut result = client
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?;
    ensure!(
        result.status() == reqwest::StatusCode::OK,
        "release metadata unavailable"
    );
    let mut body = Vec::new();
    while let Some(chunk) = result.chunk().await? {
        ensure!(
            chunk.len() <= LIMIT - body.len(),
            "release metadata too large"
        );
        body.extend_from_slice(&chunk);
    }
    release_version(&body).context("unrecognized release metadata")
}

fn permitted(msg: &Value, pinned: bool, trial: bool) -> bool {
    !trial
        && !pinned
        && msg["type"] == "desktop:release:check"
        && msg["confirmed"] == true
        && msg.as_object().is_some_and(|v| v.len() == 3)
        && msg["request_id"].as_str().is_some_and(|id| {
            id.len() == 36 && id.bytes().all(|c| c == b'-' || c.is_ascii_hexdigit())
        })
}

pub(super) async fn check(peer: &Peer, msg: &Value, trial: bool) -> Result<()> {
    let mut reply =
        json!({"type":"desktop:release:result","request_id":msg["request_id"],"ok":false});
    let Ok(permit) = IN_FLIGHT.try_acquire() else {
        return send(&peer.out, reply).await;
    };
    if !permitted(msg, peer.pinned.is_some(), trial) {
        return send(&peer.out, reply).await;
    }
    let out = peer.out.clone();
    tokio::spawn(async move {
        let _permit = permit;
        tokio::select! {
            _ = out.closed() => return,
            result = latest() => if let Ok(version) = result {
                reply["ok"] = true.into();
                reply["version"] = version.into();
            }
        }
        let _ = send(&out, reply).await;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_checks_require_a_confirmed_regular_main_request_without_overrides() {
        let mut request = json!({"type":"desktop:release:check", "request_id":"58943acd-f98e-45df-b6a6-680bc589d475","confirmed":true});
        assert!(permitted(&request, false, false));
        assert!(!permitted(&request, true, false));
        assert!(!permitted(&request, false, true));
        request["confirmed"] = false.into();
        assert!(!permitted(&request, false, false));
        request["confirmed"] = true.into();
        request["url"] = "https://example.invalid".into();
        assert!(!permitted(&request, false, false));
    }

    #[test]
    fn only_the_version_can_cross_the_release_boundary() {
        let valid = json!({"tag_name":"v1.2.3","draft":false,"prerelease":false,
            "html_url":"https://example.invalid","body":"untrusted notes"});
        assert_eq!(
            release_version(valid.to_string().as_bytes()).as_deref(),
            Some("1.2.3")
        );
        for (key, bad) in [
            ("draft", json!(true)),
            ("prerelease", json!(true)),
            ("tag_name", json!("v2.0.0\nother")),
            ("tag_name", json!("https://example.invalid")),
            ("tag_name", json!("1".repeat(129))),
        ] {
            let mut changed = valid.clone();
            changed[key] = bad;
            assert!(release_version(changed.to_string().as_bytes()).is_none());
        }
        assert!(release_version(&vec![b' '; LIMIT + 1]).is_none());
    }
}
