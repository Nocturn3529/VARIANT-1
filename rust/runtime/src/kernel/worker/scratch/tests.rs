use super::*;

#[test]
fn mutation_and_kernel_workspaces_are_independent() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = Arc::new(Scratch::pin(Directory::open(profile.path(), false)?)?);
    let chat = root.generation()?;
    let work = root.mutation()?;
    let first = work.path().to_owned();
    let second = chat.path().to_owned();
    assert!(first
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("mutation-"));
    assert!(second
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("worker-"));
    work.publish("example", b"fixture")?;
    assert_eq!(std::fs::read(first.join("example"))?, b"fixture");
    assert!(!second.join("example").exists());
    work.remove()?;
    drop(work);
    assert!(!first.exists());
    chat.check()?;
    drop(chat);
    assert!(!second.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn replaced_root_is_refused_before_workspace_creation() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let path = profile.path().join("root");
    let root = Arc::new(Scratch::pin(Directory::open(&path, true)?)?);
    std::fs::rename(&path, profile.path().join("old"))?;
    std::fs::create_dir(&path)?;
    assert!(root.mutation().is_err());
    assert_eq!(std::fs::read_dir(path)?.count(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn replacement_directory_survives_release_and_cleanup() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = Arc::new(Scratch::pin(Directory::open(profile.path(), false)?)?);
    let work = root.mutation()?;
    let name = work.path().to_path_buf();
    std::fs::rename(&name, profile.path().join("other"))?;
    std::fs::create_dir(&name)?;
    std::fs::write(name.join("kept"), b"unchanged")?;
    assert!(work.publish("example", b"fixture").is_err());
    assert!(work.remove().is_err());
    drop(work);
    assert!(!name.join("example").exists());
    assert_eq!(std::fs::read(name.join("kept"))?, b"unchanged");
    Ok(())
}
