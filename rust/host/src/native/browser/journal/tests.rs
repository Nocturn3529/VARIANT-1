use super::*;
use std::fs;
use tempfile::tempdir;

fn owner(journal: &Journal, chat: &str) -> Result<Scope> {
    Ok(Scope {
        chat_id: chat.to_owned(),
        session: format!("builtin:{chat}"),
        chat: digest(&journal.0.key, "chat", chat)?,
        audience: digest(&journal.0.key, "test-scope", chat)?,
        authority: digest(&journal.0.key, "test-owner", chat)?,
    })
}

fn sample(journal: &Journal, scope: &Scope, key: &str, modifying: bool) -> Result<Record> {
    let id = operation_id(&journal.0.key, &scope.chat, Some(&json!(key)), &Value::Null)?;
    Ok(Record {
        id,
        chat: scope.chat.clone(),
        audience: scope.audience.clone(),
        authority: scope.authority.clone(),
        request: digest(&journal.0.key, "request", ("field", "private-text"))?,
        target: target_id(&journal.0.key, "https://fixture.invalid/private-url")?,
        action: if modifying { "fill" } else { "read" }.into(),
        modifying,
        generation: 12,
        epoch: 21,
        revision: 44,
        state: State::Dispatched,
        created: now(),
        updated: now(),
        interrupted: false,
        downloads: None,
        attachment_epoch: None,
        trace: None,
    })
}

#[test]
fn initialization_interruption_publishes_only_the_complete_journal() -> Result<()> {
    let root = tempdir()?;
    let browser = Directory::open(&root.path().join("data/browser"), true)?;
    let interrupted = browser.child(".operations-incomplete", true)?;
    drop(private_key(&interrupted, true)?);
    let journal = Journal::open(root.path())?;
    assert!(Journal::open(root.path()).is_err());
    drop(journal);
    fs::remove_file(browser.path.join(PIN))?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "owner")?;
    drop(journal.admit(sample(&journal, &scope, "token", true)?)?);
    drop(journal);
    let dir = browser.path.join("operations");
    let moved = browser.path.join("orphan");
    fs::rename(&dir, &moved)?;
    assert!(Journal::open(root.path()).is_err());
    assert!(!dir.exists());
    fs::rename(&moved, &dir)?;
    fs::remove_file(browser.path.join(PIN))?;
    assert!(Journal::open(root.path()).is_err());
    Ok(())
}

#[test]
fn missing_replaced_or_damaged_files_never_reset_the_idempotency_fence() -> Result<()> {
    for file in [DB, KEY] {
        let root = tempdir()?;
        drop(Journal::open(root.path())?);
        let path = root.path().join("data/browser/operations").join(file);
        fs::remove_file(&path)?;
        assert!(Journal::open(root.path()).is_err());
        assert!(!path.exists());
        fs::write(path, [42u8; 32])?;
        assert!(Journal::open(root.path()).is_err());
    }
    Ok(())
}

#[test]
fn restart_only_classifies_unconfirmed_operations_once() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat")?;
    let effect = sample(&journal, &scope, "submit", true)?;
    let read = sample(&journal, &scope, "inspect", false)?;
    {
        let db = journal.db()?;
        journal.write(&db, &effect)?;
        journal.write(&db, &read)?;
    }
    drop(journal);
    for _ in 0..2 {
        let journal = Journal::open(root.path())?;
        let rows = journal.history(&scope, &json!({"kind":"operations"}))?;
        assert_eq!(rows[0]["state"], "failed");
        assert_eq!(rows[1]["state"], "unknown_effect");
        let events = journal.history(&scope, &json!({"kind":"events"}))?;
        assert_eq!(events.as_array().unwrap().len(), 2);
        assert!(events
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["payload"]["recovery"] == true));
        let op = journal.admit(sample(&journal, &scope, "submit", true)?)?;
        assert!(is_unknown_effect(&op.replay().unwrap_err()));
        assert!(journal
            .admit(sample(&journal, &scope, "inspect", false)?)?
            .replay()
            .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn exact_retry_is_redacted_and_others_are_scoped_or_denied() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat-a")?;
    let sample_request = || sample(&journal, &scope, "client-secret", true);
    let op = journal.admit(sample_request()?)?;
    assert!(op.replay()?.is_none());
    let id = op.id().to_owned();
    let pending = journal.admit(sample_request()?)?;
    assert!(is_unknown_effect(&pending.replay().unwrap_err()));
    drop(pending);
    let data = json!({"ok":true,"result":{},"html":"<title>private-html</title>"});
    let result = op.settle(Ok(data)).await?;
    assert_eq!(result["operation_id"], id);
    assert_eq!(result["result"]["operation_id"], id);
    let replay = journal.admit(sample_request()?)?.replay()?.unwrap();
    assert_eq!(replay["operation_id"], id);
    assert_eq!(replay["replayed"], true);
    assert!(replay.get("html").is_none());
    for field in ["request", "authority", "audience", "target"] {
        let mut record = sample_request()?;
        match field {
            "request" => record.request += "changed",
            "authority" => record.authority += "changed",
            "audience" => record.audience += "changed",
            _ => record.target += "changed",
        }
        assert_eq!(journal.admit(record).err().unwrap().to_string(), CONFLICT);
    }
    let other = owner(&journal, "chat-b")?;
    let history = json!({"kind":"operations"});
    assert_eq!(journal.history(&other, &history)?, json!([]));
    let unrelated = journal.admit(sample(&journal, &other, "client-secret", true)?)?;
    assert!(unrelated.replay()?.is_none());
    assert_ne!(unrelated.id(), id);
    drop(unrelated);
    let rows = journal.history(&scope, &history)?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["idempotency_key"], Value::Null);
    assert_eq!(rows[0]["before"]["observation_revision"], 44);
    assert_eq!(rows[0]["state"], "committed");
    let stored = fs::read(root.path().join("data/browser/operations").join(DB))?;
    for secret in [
        "client-secret",
        "private-text",
        "private-url",
        "private-html",
        "chat-a",
    ] {
        assert!(!String::from_utf8_lossy(&stored).contains(secret));
        assert!(!rows.to_string().contains(secret) || secret == "chat-a");
    }
    Ok(())
}

#[tokio::test]
async fn events_follow_settlement_order_and_never_change_sealed_handles() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat")?;
    let mut first = sample(&journal, &scope, "first", true)?;
    first.action = "new_page".into();
    let op = journal.admit(first)?;
    let second = journal.admit(sample(&journal, &scope, "second", true)?)?;
    let failure = second.settle(Err(anyhow::anyhow!("private-error"))).await;
    assert!(failure.is_err());
    let handle = json!({"$variant1_handle":{"kind":"page","id":"url:one"}});
    assert_eq!(op.settle(Ok(handle.clone())).await?, handle);
    let events = journal.history(&scope, &json!({"kind":"events","limit":1}))?;
    assert_eq!(events[0]["kind"], "operation.failed");
    assert!(!events.to_string().contains("private-error"));
    let next = journal.history(
        &scope,
        &json!({"kind":"events","after_sequence":events[0]["sequence"]}),
    )?;
    assert_eq!(next.as_array().unwrap().len(), 1);
    assert_eq!(next[0]["kind"], "operation.committed");
    let filtered = journal.history(
        &scope,
        &json!({"kind":"operations","operation_id":next[0]["payload"]["operation_id"]}),
    )?;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["kind"], "new_page");
    Ok(())
}

#[tokio::test]
async fn deletion_fences_late_results_and_is_resumable_after_restart() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat")?;
    let op = journal.admit(sample(&journal, &scope, "pending", true)?)?;
    drop(journal.admit(sample(&journal, &scope, "lost", true)?)?);
    journal.delete("chat")?;
    assert!(is_unknown_effect(
        &op.settle(Ok(json!({}))).await.unwrap_err()
    ));
    drop(journal);
    let journal = Journal::open(root.path())?;
    journal.delete("chat")?;
    assert!(journal.history(&scope, &json!({"kind":"events"})).is_err());
    assert!(journal
        .admit(sample(&journal, &scope, "pending", true)?)
        .is_err());
    assert!(journal
        .admit(sample(&journal, &scope, "new", true)?)
        .is_err());
    assert_eq!(
        journal.db()?.query_row(
            "SELECT (SELECT count(*) FROM operations) + (SELECT count(*) FROM events)",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn modified_records_have_no_replay_or_read_authority() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat")?;
    drop(journal.admit(sample(&journal, &scope, "one", true)?)?);
    journal
        .db()?
        .execute("UPDATE operations SET proof=zeroblob(32)", [])?;
    assert!(journal
        .history(&scope, &json!({"kind":"operations"}))
        .is_err());
    assert!(journal
        .admit(sample(&journal, &scope, "one", true)?)
        .is_err());
    Ok(())
}

#[test]
fn uncertain_key_fences_a_new_owner_and_a_different_target() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "chat")?;
    let retry = || sample(&journal, &scope, "uncertain", true);
    drop(journal.admit(retry()?)?);
    for change in ["selection", "generation", "owner", "tab", "payload"] {
        let mut record = retry()?;
        match change {
            "selection" => record.audience += "new",
            "generation" => record.generation += 1,
            "owner" => record.authority += "new",
            "tab" => record.target += "new",
            _ => record.request += "new",
        }
        assert!(matches!(journal.admit(record),Err(e) if e.to_string()==CONFLICT));
    }
    assert!(is_unknown_effect(
        &journal.admit(retry()?)?.replay().unwrap_err()
    ));
    let history = journal.history(&scope, &json!({"kind":"operations"}))?;
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["state"], "unknown_effect");
    Ok(())
}

#[test]
fn damaged_event_or_index_can_never_reopen_an_uncertain_request() -> Result<()> {
    for change in [
        "UPDATE events SET seq=seq+5",
        "UPDATE events SET audience='other'",
        "DELETE FROM events",
        "PRAGMA foreign_keys=OFF; UPDATE operations SET id='moved'",
    ] {
        let root = tempdir()?;
        let journal = Journal::open(root.path())?;
        let scope = owner(&journal, "chat")?;
        let request = || sample(&journal, &scope, "uncertain", true);
        drop(journal.admit(request()?)?);
        journal.db()?.execute_batch(change)?;
        assert!(journal
            .history(&scope, &json!({"kind":"operations"}))
            .is_err());
        assert!(journal.admit(request()?).is_err());
        assert_eq!(
            journal
                .db()?
                .query_row("SELECT count(*) FROM operations", [], |r| r
                    .get::<_, i64>(0))?,
            1
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn no_profile_file_or_sidecar_may_redirect_the_journal() -> Result<()> {
    use std::os::unix::fs::symlink;
    for name in [
        "profile.key",
        "journal.sqlite3",
        "journal.sqlite3-wal",
        "journal.sqlite3-shm",
        "journal.sqlite3-journal",
    ] {
        let root = tempdir()?;
        drop(Journal::open(root.path())?);
        let path = root.path().join("data/browser/operations").join(name);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let outside = root.path().join("outside");
        fs::write(&outside, b"untouched")?;
        symlink(&outside, path)?;
        assert!(Journal::open(root.path()).is_err());
        assert_eq!(fs::read(outside)?, b"untouched");
    }
    Ok(())
}

#[tokio::test]
async fn only_committed_downloads_can_be_read_or_reattached_after_restart() -> Result<()> {
    let root = tempdir()?;
    let journal = Journal::open(root.path())?;
    let scope = owner(&journal, "actor")?;
    let make = |name| {
        let mut request = sample(&journal, &scope, name, true)?;
        request.action = "navigate".into();
        journal.admit(request)
    };
    let mut read = journal.admit(sample(&journal, &scope, "read", false)?)?;
    assert!(read.accept_downloads("read".into(), Some(21)).is_err());
    drop(read);
    let mut cancelled = make("cancelled")?;
    cancelled.accept_downloads("never-published".into(), Some(21))?;
    drop(cancelled);
    let mut failed = make("failed")?;
    failed.accept_downloads("unknown".into(), Some(21))?;
    assert!(failed.settle(Err(unknown_effect(UNCERTAIN))).await.is_err());
    let query = json!({"kind":"downloads"});
    assert_eq!(journal.history(&scope, &query)?, json!([]));
    let mut completed = make("done")?;
    let id = completed.id().to_owned();
    let target = completed.target().to_owned();
    let reference = format!("artifact://sha256/{}", "c".repeat(64));
    assert!(completed
        .accept_downloads(reference.clone(), Some(0))
        .is_err());
    completed.accept_downloads(reference.clone(), Some(21))?;
    assert!(completed
        .accept_downloads("other".into(), Some(21))
        .is_err());
    completed.settle(Ok(json!({}))).await?;
    drop(journal);

    let journal = Journal::open(root.path())?;
    let other = owner(&journal, "other")?;
    assert_eq!(journal.history(&other, &query)?, json!([]));
    for document in [("foreign", 21), (target.as_str(), 22)] {
        assert_eq!(journal.query(&scope, &query, Some(document))?, json!([]));
    }
    let saved = journal.query(&scope, &query, Some((&target, 21)))?;
    assert_eq!(
        saved,
        json!([{"operation_id":id, "target_id":target, "manifest":reference}])
    );
    let mut request = sample(&journal, &scope, "done", true)?;
    request.action = "navigate".into();
    let mut replay = journal.admit(request)?;
    assert_eq!(replay.download_manifest(), Some(reference.as_str()));
    assert!(replay.accept_downloads("other".into(), Some(21)).is_err());
    assert!(!replay.replay()?.unwrap().to_string().contains(&reference));
    assert!(!journal
        .history(&scope, &json!({"kind":"operations"}))?
        .to_string()
        .contains(&reference));
    journal.db()?.execute(
        "UPDATE operations SET proof=zeroblob(32) WHERE id=?1",
        [&id],
    )?;
    assert!(journal.history(&scope, &query).is_err());
    Ok(())
}
