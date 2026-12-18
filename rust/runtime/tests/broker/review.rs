use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use variant1_runtime::files::Files;

fn yes(preview: &Value) -> Value {
    json!({"approved":true,"approval_id":preview["approval_id"],"preview_digest":preview["preview_digest"]})
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[tokio::test]
async fn patch_review_pins_a_complete_batch_and_keeps_diff_out_of_receipts() -> Result<()> {
    let mut registry = ToolRegistry::default();
    let approvals = Arc::new(Mutex::new(Vec::new()));
    let sink = approvals.clone();
    registry.review_patch(move |call, preview, cancel| {
        let sink = sink.clone();
        Box::pin(async move {
            ensure!(!cancel.is_cancelled(), "premature cancellation");
            ensure!(
                call.alias == "apply_patch"
                    && preview["origin"] == call.origin
                    && preview["scope"] == call.owner["scope"]
                    && preview["workspace_root_ids"] == call.workspace_root_ids,
                "wrong scope"
            );
            let journal = call.cwd.parent().unwrap().join("data/file-patches");
            let lock = fs::File::options()
                .read(true)
                .write(true)
                .open(journal.join(".variant1-patch.lock"))?;
            lock.try_lock()?;
            drop(lock);
            tokio::task::yield_now().await;
            let decision = yes(&preview);
            sink.lock().unwrap().push(preview);
            Ok(decision)
        })
    })?;
    ensure!(
        registry
            .review_patch(|_, _, _| Box::pin(async { Ok(Value::Null) }))
            .is_err(),
        "second reviewer installed"
    );
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    fs::write(f.cwd.join("a.txt"), "before\r\n秘密\n")?;
    fs::write(f.cwd.join("old.txt"), "remove-me")?;
    let reply = f
        .invoke(
            "build",
            "approved",
            r#"
out = await tools.apply_patch.async_(changes=[
    dict(path='a.txt', action='replace', find='before', replace='middle', expected_matches=1),
    dict(path='./a.txt', action='replace', find='middle', replace='after', expected_matches=1),
    dict(path='b.txt', action='create', content='一\n'),
    dict(path='old.txt', action='delete')])
print(out)
"#,
        )
        .await?;
    assert_eq!(fs::read(f.cwd.join("a.txt"))?, "after\r\n秘密\n".as_bytes());
    assert_eq!(fs::read(f.cwd.join("b.txt"))?, "一\n".as_bytes());
    assert!(!f.cwd.join("old.txt").exists());
    assert!(!reply.text.contains("秘密") && !reply.text.contains("remove-me"));
    let mut previews = approvals.lock().unwrap().clone();
    assert_eq!(previews.len(), 1);
    let mut preview = previews.pop().unwrap();
    assert_eq!(preview["schema"], "variant1.patch-review.v1");
    assert_eq!(preview["chat_id"], "alpha");
    assert_eq!(preview["run_id"], "r1");
    assert_eq!(preview["kernel_generation"], 1);
    assert_eq!(preview["complete"], true);
    #[cfg(windows)]
    let cwd = std::path::absolute(&f.cwd)?;
    #[cfg(not(windows))]
    let cwd = f.cwd.canonicalize()?;
    assert_eq!(preview["cwd"], json!(cwd));
    assert_eq!(preview["origin"]["cell_execution_id"], "approved");
    assert_eq!(preview["files"].as_array().unwrap().len(), 3);
    let row = &preview["files"][0];
    assert_eq!(row["path"], json!(cwd.join("a.txt")));
    assert_eq!(row["action"], "replace");
    assert_eq!(row["operations"], json!(["replace", "replace"]));
    assert_eq!(row["base"]["sha256"], digest("before\r\n秘密\n".as_bytes()));
    assert_eq!(
        row["result"]["sha256"],
        digest("after\r\n秘密\n".as_bytes())
    );
    assert!(row["diff"]
        .as_str()
        .unwrap()
        .contains("-before\r\n+after\r\n"));
    assert_eq!(preview["files"][1]["action"], "create");
    assert_eq!(preview["files"][1]["base"]["exists"], false);
    assert_eq!(preview["files"][2]["action"], "delete");
    assert_eq!(preview["files"][2]["result"]["exists"], false);
    let seal = preview
        .as_object_mut()
        .unwrap()
        .remove("preview_digest")
        .unwrap();
    variant1_kernel_supervisor::bridge::canonicalize(&mut preview)?;
    assert_eq!(digest(&serde_json::to_vec(&preview)?), seal);
    let connection =
        Connection::open(f.temp.path().join("data/astb/kernel-tool-receipts.sqlite3"))?;
    let receipt: String = connection.query_row(
        "SELECT metadata FROM kernel_tool_outcome WHERE status='ok'",
        [],
        |r| r.get(0),
    )?;
    assert!(
        !receipt.contains("秘密")
            && !receipt.contains("remove-me")
            && !receipt.contains("\"diff\"")
    );
    let metadata: Value = serde_json::from_str(&receipt)?;
    assert_eq!(metadata["preview_digest"], seal);
    assert_eq!(metadata["approval_id"], preview["approval_id"]);
    drop(connection);
    assert_eq!(
        Files::recover_patches(f.temp.path().join("data/file-patches"))?,
        0
    );
    f.close().await
}

#[tokio::test]
async fn patch_review_refusal_replay_and_stale_targets_stop_without_any_other_writes() -> Result<()>
{
    let mut registry = ToolRegistry::default();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let prior = Arc::new(Mutex::new(Value::Null));
    registry.review_patch(move |call, preview, _| {
        let previous = prior.clone();
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let mut decision = yes(&preview);
            match call.args["changes"][1]["path"].as_str().unwrap() {
                "denied" => {
                    *previous.lock().unwrap() = decision;
                    return Ok(json!({"approved":false}));
                }
                "replay" => return Ok(previous.lock().unwrap().clone()),
                "other" => decision["approval_id"] = json!("patch_foreign"),
                "digest" => decision["preview_digest"] = json!("f".repeat(64)),
                "timeout" => anyhow::bail!("private fixture error must not leak"),
                "modified" => fs::write(call.cwd.join("modified"), "different")?,
                "replaced" => {
                    fs::rename(call.cwd.join("replaced"), call.cwd.join("backup"))?;
                    fs::write(call.cwd.join("replaced"), "original")?;
                }
                "appeared" => fs::write(call.cwd.join("appeared"), "someone else")?,
                "parent/new" => {
                    fs::rename(call.cwd.join("parent"), call.cwd.join("old"))?;
                    fs::create_dir(call.cwd.join("parent"))?;
                }
                "unknown" => {
                    return Err(variant1_runtime::broker::unknown_effect(
                        "unverified approval",
                    ))
                }
                name => anyhow::bail!("unexpected target: {name}"),
            }
            Ok(decision)
        })
    })?;
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    for path in ["first", "modified", "replaced"] {
        fs::write(f.cwd.join(path), "original")?;
    }
    fs::create_dir(f.cwd.join("parent"))?;
    f.invoke("build","negative",r#"
for name in ['denied','replay','other','digest','timeout','modified','replaced','appeared','parent/new','unknown']:
    try:
        tools.apply_patch(changes=[dict(path='first',content='changed'),dict(path=name,content='changed')])
    except Exception as exc:
        assert 'private fixture error' not in str(exc)
    else:
        raise AssertionError('unexpected approval '+name)
"#).await?;
    assert_eq!(seen.load(Ordering::SeqCst), 10);
    for name in [
        "denied",
        "replay",
        "other",
        "digest",
        "timeout",
        "unknown",
        "parent/new",
        "old/new",
    ] {
        assert!(!f.cwd.join(name).exists(), "{name}");
    }
    assert_eq!(fs::read(f.cwd.join("appeared"))?, b"someone else");
    assert_eq!(fs::read(f.cwd.join("modified"))?, b"different");
    for name in ["first", "replaced", "backup"] {
        assert_eq!(fs::read(f.cwd.join(name))?, b"original");
    }
    assert_eq!(
        fs::read_dir(f.temp.path().join("data/file-patches/receipts"))?.count(),
        0
    );
    let db = Connection::open(f.temp.path().join("data/astb/kernel-tool-receipts.sqlite3"))?;
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM kernel_tool_outcome WHERE status='unknown_effect'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    drop(db);
    f.close().await
}

#[tokio::test]
async fn patch_review_never_presents_incomplete_or_unsafe_previews() -> Result<()> {
    let mut registry = ToolRegistry::default();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    registry.review_patch(move |_, _, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(json!({"approved":false})) })
    })?;
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    fs::write(f.cwd.join("binary"), b"test\xff")?;
    fs::write(f.cwd.join("original"), "test")?;
    fs::hard_link(f.cwd.join("original"), f.cwd.join("linked"))?;
    fs::write(f.cwd.join("large"), "line\n".repeat(106000))?;
    fs::create_dir(f.cwd.join(".git"))?;
    fs::write(f.cwd.join(".git/config"), "unmodified")?;
    f.invoke("build","unsafe",r#"
for name, content in [('binary','ok'),('linked','ok'),('../escape','no'),('missing/child','no'),('large','changed'),('hidden\u202efile','no'),('text','misleading\u202echange'),('.git/config','no'),('text','a\rb')]:
    try:
        tools.apply_patch(path=name,content=content)
    except Exception:
        pass
    else:
        raise AssertionError(name)
"#).await?;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(!f.temp.path().join("escape").exists());
    assert!(!f.cwd.join("missing").exists());
    assert_eq!(fs::read(f.cwd.join(".git/config"))?, b"unmodified");
    f.close().await
}

#[tokio::test]
async fn patch_review_cancels_while_waiting_and_never_commits_late() -> Result<()> {
    use tokio::sync::Notify;
    let mut registry = ToolRegistry::default();
    let started = Arc::new(Notify::new());
    let signal = started.clone();
    registry.review_patch(move |_, preview, cancel| {
        let signal = signal.clone();
        Box::pin(async move {
            signal.notify_one();
            cancel.cancelled().await;
            Ok(yes(&preview))
        })
    })?;
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    let mut request = f.request("cancel", "tools.apply_patch(path='late',content='late')")?;
    let handler = f.tools.prepare(&mut request, "build")?;
    let (stop, cancel) = watch::channel(false);
    let (progress, _rx) = mpsc::channel(8);
    let (result, ()) = tokio::time::timeout(Duration::from_secs(14), async {
        tokio::join!(
            f.manager.execute(request, handler, cancel, progress),
            async {
                started.notified().await;
                stop.send_replace(true);
            }
        )
    })
    .await?;
    let result = result?;
    assert_eq!(result.status, "cancelled", "{}", result.to_dict());
    f.invoke(
        "build",
        "subsequent",
        "print(len(tools.glob(pattern='late')))",
    )
    .await?;
    assert!(!f.cwd.join("late").exists());
    assert_eq!(
        fs::read_dir(f.temp.path().join("data/file-patches/receipts"))?.count(),
        0
    );
    f.close().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn patch_review_two_chats_can_wait_and_only_the_first_can_publish() -> Result<()> {
    use tokio::sync::Barrier;
    let mut registry = ToolRegistry::default();
    let both = Arc::new(Barrier::new(2));
    let ids = Arc::new(Mutex::new(Vec::new()));
    let seen = ids.clone();
    registry.review_patch(move |call, preview, _| {
        let both = both.clone();
        let seen = seen.clone();
        Box::pin(async move {
            seen.lock()
                .unwrap()
                .push((call.chat_id, preview["approval_id"].clone()));
            tokio::time::timeout(Duration::from_secs(4), both.wait()).await?;
            Ok(yes(&preview))
        })
    })?;
    let Some(f) = Fixture::new(registry)? else {
        return Ok(());
    };
    let run = |chat: &'static str| {
        let f = &f;
        async move {
            let code=format!("try:\n    tools.apply_patch(path='claim',content='{chat}')\nexcept Exception:\n    print('stale')\nelse:\n    print('published')");
            let mut req = f.request(chat, &code)?;
            req.chat_id = chat.into();
            req.generation = f.manager.generation(chat)?;
            let handler = f.tools.prepare(&mut req, "build")?;
            let (_keep, cancel) = watch::channel(false);
            let (progress, _rx) = mpsc::channel(8);
            let answer = f.manager.execute(req, handler, cancel, progress).await?;
            ensure!(answer.status == "ok", "{}", answer.to_dict());
            Ok::<_, anyhow::Error>(answer.text.trim().to_string())
        }
    };
    let (a, b) = tokio::try_join!(run("alpha"), run("beta"))?;
    let winner = fs::read_to_string(f.cwd.join("claim"))?;
    match (a.as_str(), b.as_str()) {
        ("published", "stale") => assert_eq!(winner, "alpha"),
        ("stale", "published") => assert_eq!(winner, "beta"),
        _ => anyhow::bail!("unexpected concurrent result {a} {b}"),
    }
    let ids = ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0].0, ids[1].0);
    assert_ne!(ids[0].1, ids[1].1);
    assert_eq!(
        fs::read_dir(f.temp.path().join("data/file-patches/receipts"))?.count(),
        1
    );
    f.close().await
}
