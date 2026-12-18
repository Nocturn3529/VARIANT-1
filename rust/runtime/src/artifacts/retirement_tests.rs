use super::ArtifactStore;
use anyhow::Result;
use std::fs;

#[test]
fn retirement_between_verification_and_publication_prevents_export_and_regrant() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cas = root.path().join("cas");
    let destination = root.path().join("output.txt");
    fs::write(&destination, b"unchanged")?;
    let stale = ArtifactStore::open(&cas)?;
    let active = ArtifactStore::open(&cas)?;
    let key = stale.put_text("private", "note", "chat")?;
    let verified = stale.stat(&key, Some("chat"), true)?;
    let result = stale.export_checked(&key, "chat", &destination, true, &|| Ok(()), &|| {
        active.retire_scope("chat")
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&destination)?, b"unchanged");
    assert_eq!(fs::read_dir(root.path())?.count(), 2);
    assert!(stale.grant_verified(&verified, "late").is_err());
    assert!(active.list_scope("late", 10, "")?.is_empty());
    assert!(active.list_scope("chat", 10, "")?.is_empty());
    Ok(())
}
