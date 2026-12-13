use super::*;
use std::thread;
use tempfile::tempdir;

#[test]
fn creates_only_missing_files_and_never_rewrites_an_existing_document() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let config = root.join("config");
    fs::create_dir(&config)?;
    let custom = br#"{"mode":"local","local":{"model":"/tmp/m.gguf"},"extra":9007199254740993}"#;
    let damaged = b"{bad";
    fs::write(config.join("llm_config.json"), custom)?;
    fs::write(config.join("tools.json"), damaged)?;
    for _ in 0..2 {
        let keys = initialize(root, None, None, false)?;
        assert!(keys.models.is_none() && keys.services.is_none());
        assert!(!root.join("private").exists());
        assert_eq!(fs::read(config.join("llm_config.json"))?, custom);
        assert_eq!(fs::read(config.join("tools.json"))?, damaged);
        assert_eq!(fs::read(config.join("messaging.json"))?, DEFAULTS[2].1);
    }
    fs::write(config.join("llm_config.json"), damaged)?;
    initialize(root, None, None, false)?;
    assert_eq!(fs::read(config.join("llm_config.json"))?, damaged);
    Ok(())
}

#[test]
fn concurrent_initializations_publish_complete_defaults_without_replacement() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    thread::scope(|scope| {
        let tasks: Vec<_> = (0..12)
            .map(|_| scope.spawn(|| initialize(root, None, None, false)))
            .collect();
        for task in tasks {
            task.join().unwrap().unwrap();
        }
    });
    let config = root.canonicalize()?.join("config");
    for &(name, expected) in DEFAULTS {
        let path = config.join(name);
        assert_eq!(fs::read(&path)?, expected);
        assert!(!publish(
            &path,
            stage(&config, b"must not replace", false)?,
            false
        )?);
        assert_eq!(fs::read(&path)?, expected);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        }
    }
    assert_eq!(fs::read_dir(config)?.count(), DEFAULTS.len());
    Ok(())
}

#[test]
fn provisioning_requires_an_explicit_local_choice_and_never_adopts_it() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let other = tempdir()?;
    let key = root.join(KEY);
    let outside = other.path().join(KEY);
    assert!(initialize(root, None, None, true).is_err());
    assert!(initialize(root, Some(KEY.into()), None, true).is_err());
    assert!(initialize(
        root,
        Some(root.join("config/../private/secretstore.key")),
        None,
        true
    )
    .is_err());
    assert!(initialize(root, Some(outside.clone()), None, true).is_err());
    assert!(initialize(root, None, Some(key.clone()), false).is_err());
    assert!(!key.exists() && !outside.exists());
    let first = initialize(root, Some(key.clone()), None, true)?;
    assert_eq!(first.models, Some(root.canonicalize()?.join(KEY)));
    assert!(first.services.is_none());
    let before = fs::read(&key)?;
    let token = CredentialStore::open(&key)?.seal("disposable")?;
    assert!(!token.encoded().contains("disposable"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(&key)?.mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(root.join("private"))?.mode() & 0o777, 0o700);
        assert!(token.encoded().starts_with("fernet:"));
    }
    #[cfg(windows)]
    assert!(token.encoded().starts_with("dpapi:"));
    let both = initialize(root, Some(key.clone()), Some(key.clone()), true)?;
    assert_eq!(both.models, both.services);
    assert_eq!(fs::read(&key)?, before);
    let off = initialize(root, None, None, false)?;
    assert!(off.models.is_none() && off.services.is_none());
    let external = initialize(other.path(), None, Some(key.clone()), false)?;
    assert_eq!(external.services.as_ref(), Some(&key));
    assert!(!outside.exists());
    fs::remove_file(&key)?;
    assert!(initialize(root, None, Some(key.clone()), true).is_err());
    assert!(!key.exists());
    Ok(())
}

#[test]
fn existing_ciphertext_or_uncertain_state_prevent_key_creation() -> Result<()> {
    for (name, bytes) in [
        (
            "llm_config.json",
            r#"{"cloud":{"keys":{"openai":"fernet:external"}}}"#,
        ),
        (
            "llm_config.json",
            r#"{"cloud":{"credential_pools":{"vendor":[{"secret":"dpapi:external"}]}}}"#,
        ),
        (
            "llm_config.json",
            r#"{"cloud":{"oauth":{"provider":{"token":"opaque"}}}}"#,
        ),
        ("llm_config.json", "invalid"),
        ("messaging_credentials.json", "{}"),
        ("connector_auth.json", "{}"),
    ] {
        let tmp = tempdir()?;
        let root = tmp.path();
        let config = root.join("config");
        fs::create_dir(&config)?;
        fs::write(config.join(name), bytes)?;
        let key = root.join(KEY);
        assert!(initialize(root, Some(key.clone()), None, true).is_err());
        assert!(!key.exists() && !root.join("private/secretstore.issued").exists());
        assert_eq!(fs::read_to_string(config.join(name))?, bytes);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn directory_links_shared_files_and_untrusted_key_parents_are_refused() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempdir()?;
    let root = tmp.path();
    let outside = tempdir()?;
    let config = root.join("config");
    let settings = config.join("llm_config.json");
    let key = root.join(KEY);
    symlink(outside.path(), &config)?;
    assert!(initialize(root, None, None, false).is_err());
    fs::remove_file(&config)?;
    fs::create_dir(&config)?;
    symlink(outside.path().join("missing"), &settings)?;
    assert!(initialize(root, None, None, false).is_err());
    assert!(!config.join("tools.json").exists());
    fs::remove_file(&settings)?;
    fs::write(&settings, "{}")?;
    fs::hard_link(&settings, config.join("alias"))?;
    assert!(initialize(root, None, None, false).is_err());
    fs::remove_file(config.join("alias"))?;
    let private = root.join("private");
    symlink(outside.path(), &private)?;
    assert!(initialize(root, None, Some(key.clone()), true).is_err());
    fs::remove_file(&private)?;
    fs::create_dir(&private)?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o755))?;
    assert!(initialize(root, None, Some(key.clone()), true).is_err());
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
    symlink(outside.path().join("out"), &key)?;
    assert!(initialize(root, None, Some(key.clone()), true).is_err());
    assert_eq!(fs::read_dir(outside.path())?.count(), 0);
    fs::remove_file(&key)?;
    fs::write(&key, "invalid key")?;
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    assert!(initialize(root, None, Some(key.clone()), true).is_err());
    assert_eq!(fs::read_to_string(&key)?, "invalid key");
    Ok(())
}
