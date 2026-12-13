use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use variant1_runtime::{broker::ToolRegistry, extensions::Extensions, skills::Skills};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn seed(root: &Path, id: &str, version: &str, name: &str, body: &str) -> Result<(String, PathBuf)> {
    let text = format!(
        "\u{feff}---\r\nname: '{name}'\r\ndescription: \"Example skill\"\r\n---\r\n{body}\r\n"
    );
    let hash = sha(text.as_bytes());
    let package = format!("demo.{id}");
    let digest = sha(format!("{package}:{version}:{hash}").as_bytes());
    let base = root.join("extensions");
    let source = base.join("packages").join(&digest).join("source");
    let path = source.join("demo/SKILL.md");
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, &text)?;
    let normalized = body.replace("\r\n", "\n");
    let descriptor = json!({
        "id":id,"name":name,"description":"Example skill","path":"demo/SKILL.md",
        "body_sha256":sha(normalized.as_bytes()),"body_chars":normalized.chars().count(),
        "resources":[{"path":"SKILL.md","bytes":text.len(),"sha256":hash}]
    });
    let db = Connection::open(base.join("extensions.sqlite3"))?;
    db.execute(
        "INSERT INTO extension_package_v2 VALUES(?1,?2,?3,'package','{}','[]',?4,'','{}','ready',1)",
        params![package,version,digest,source.display().to_string()]
    )?;
    db.execute(
        "INSERT INTO extension_contribution_v2 VALUES(?1,'skills',?2,?3,?4)",
        params![
            digest,
            id,
            descriptor.to_string(),
            sha(descriptor.to_string().as_bytes())
        ],
    )?;
    db.execute(
        "INSERT OR REPLACE INTO extension_activation_v2 VALUES(?1,?2,'rev','',1)",
        params![package, digest],
    )?;
    Ok((digest, path))
}

#[test]
fn absence_is_empty_registration_is_read_only_and_scope_cannot_be_overridden() -> Result<()> {
    let root = tempfile::tempdir()?;
    let skills = Skills::open(root.path())?;
    assert_eq!(skills.count()?, 0);
    assert!(!root.path().join("extensions").exists());
    let mut registry = ToolRegistry::default();
    skills.register(&mut registry)?;
    assert!(skills.register(&mut registry).is_err());
    for args in [
        json!({"operation":"search","query":"demo","limit":51}),
        json!({"operation":"inspect","name":"unknown"}),
        json!({"operation":"search","query":"","chat_id":"other"}),
        json!({"operation":"install","path":"/"}),
    ] {
        assert!(skills.invoke("chat", &args).is_err());
    }
    Ok(())
}

#[test]
fn metadata_search_and_inspection_follow_active_and_pinned_digests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ext = Extensions::open(root.path(), "0.1.0", vec![])?;
    let (prior, _) = seed(root.path(), "sample", "1.0.0", "Straße", "earlier")?;
    let (_, file) = seed(root.path(), "sample", "1.1.0", "Straße", "first\r\nनमस्ते")?;
    seed(root.path(), "demo", "1.0.0", "Abstract", "other")?;
    let db = Connection::open(root.path().join("extensions/extensions.sqlite3"))?;
    db.execute(
        "INSERT INTO extension_pin_v2 VALUES('old','demo.sample',?1,'rev',1)",
        [&prior],
    )?;
    let skills = ext.skills();
    let list = skills.list("current")?;
    assert_eq!(list[0]["name"], "Abstract");
    let search = skills.invoke(
        "current",
        &json!({"operation":"search","query":"strasse","limit":1}),
    )?;
    assert_eq!(search[0]["name"], "Straße");
    assert_eq!(search[0]["immutable"], true);
    assert!(search[0].get("instructions").is_none());
    assert_eq!(
        skills.inspect("current", " STRASSE ")?.unwrap()["instructions"],
        "first\r\nनमस्ते"
    );
    assert_eq!(
        skills.inspect("old", "sample")?.unwrap()["instructions"],
        "earlier"
    );
    db.execute(
        "DELETE FROM extension_activation_v2 WHERE package_id='demo.sample'",
        [],
    )?;
    assert_eq!(skills.inspect("current", "sample")?, None);
    assert_eq!(
        skills.inspect("old", "sample")?.unwrap()["package_digest"],
        prior
    );
    assert!(file.exists());
    Ok(())
}

#[test]
fn changed_files_descriptors_and_untrusted_links_cannot_supply_instructions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ext = Extensions::open(root.path(), "0.1.0", vec![])?;
    let (_, file) = seed(root.path(), "test", "1.0.0", "Demo", "original")?;
    let skills = ext.skills();
    let original = fs::read(&file)?;
    fs::write(&file, "changed")?;
    assert!(skills.inspect("chat", "test").is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&file)?;
        let outside = root.path().join("outside");
        fs::write(&outside, original)?;
        std::os::unix::fs::symlink(outside, &file)?;
        assert!(skills.inspect("chat", "test").is_err());
    }
    #[cfg(not(unix))]
    fs::write(&file, original)?;
    let db = Connection::open(root.path().join("extensions/extensions.sqlite3"))?;
    db.execute(
        "UPDATE extension_contribution_v2 SET descriptor_json='{}'",
        [],
    )?;
    assert!(skills.list("chat").is_err());
    Ok(())
}
