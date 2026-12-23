use super::{event, script, wait_until, WAIT};
use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use tokio::{sync::mpsc, time::timeout};
use variant1_runtime::speech::Speech;

const PROBE: &str = r#"
import json, os, pathlib, sys, time
assert sys.flags.isolated and sys.dont_write_bytecode
assert os.environ["HF_HUB_OFFLINE"] == os.environ["TRANSFORMERS_OFFLINE"] == "1"
job = json.load(sys.stdin)
assert job["provider"] == "probe" and set(job) == {"provider", "modules"}
with open("starts", "a") as log:
    print(os.getpid(), file=log)
while not pathlib.Path("release").exists():
    time.sleep(.01)
if pathlib.Path("fail").exists():
    sys.exit(5)
print('["edge"]')
"#;

fn edge(state: &Value) -> bool {
    state["tts"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == "edge" && row["available"] == true)
}

#[tokio::test]
async fn passive_reads_and_shutdown_do_not_prepare_a_packaged_speech_worker() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("must-not-run");
    fs::write(&file, [])?;
    let speech = Speech::new(root, root, json!({}), Value::Null)?.with_worker(&file)?;
    assert!(!edge(&speech.state()));
    assert!(!root.join("data/speech").exists());
    timeout(WAIT, speech.shutdown()).await??;
    assert!(speech.discover_engines().await.is_err());
    assert!(!root.join("data/speech").exists());
    Ok(())
}

#[tokio::test]
async fn first_legacy_roster_and_concurrent_readers_share_one_offline_probe() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let Some(python) = script(root, "speech-probe", PROBE)? else {
        return Ok(());
    };
    let service = Speech::new(root, root, json!({}), Value::Null)?.with_python(&python)?;
    let (tx, mut rx) = mpsc::channel(4);
    let session = service.session(tx);
    let passive = service.state();
    assert!(!edge(&passive));
    session
        .dispatch("one", &json!({"type":"tts:voices"}))
        .await?;
    wait_until(|| root.join("starts").is_file()).await?;
    let mut reads = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let service = service.clone();
        reads.spawn(async move { service.discover_engines().await });
    }
    tokio::task::yield_now().await;
    assert!(reads.try_join_next().is_none());
    assert!(rx.is_empty());
    fs::write(root.join("release"), [])?;
    let update = event(&mut rx).await?;
    assert_eq!(update["type"], "engine");
    assert!(edge(&update["voice"]));
    assert_eq!(
        update["voice"]["tts"]["config_key"],
        passive["tts"]["config_key"]
    );
    assert_eq!(event(&mut rx).await?["type"], "tts:voices");
    while let Some(result) = timeout(WAIT, reads.join_next()).await? {
        result??;
    }
    service.discover_engines().await?;
    assert!(edge(&service.state()));
    assert_eq!(fs::read_to_string(root.join("starts"))?.lines().count(), 1);
    service.shutdown().await
}

#[tokio::test]
async fn cancelled_waiters_and_shutdown_never_restart_a_probe() -> Result<()> {
    for failed in [true, false] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let Some(python) = script(root, "speech-probe", PROBE)? else {
            return Ok(());
        };
        let speech = Speech::new(root, root, json!({}), Value::Null)?.with_python(&python)?;
        let start = |speech: Speech| tokio::spawn(async move { speech.discover_engines().await });
        let cancelled = start(speech.clone());
        wait_until(|| root.join("starts").is_file()).await?;
        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        let second = start(speech.clone());
        if failed {
            fs::write(root.join("fail"), [])?;
            fs::write(root.join("release"), [])?;
            timeout(WAIT, second).await???;
            speech.discover_engines().await?;
            timeout(WAIT, speech.shutdown()).await??;
        } else {
            timeout(WAIT, speech.shutdown()).await??;
            assert!(timeout(WAIT, second).await??.is_err());
        }
        assert!(speech.discover_engines().await.is_err());
        assert!(!edge(&speech.state()));
        assert_eq!(fs::read_to_string(root.join("starts"))?.lines().count(), 1);
    }
    Ok(())
}
