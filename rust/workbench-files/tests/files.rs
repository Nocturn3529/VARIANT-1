use std::{
    fs,
    io::{self, ErrorKind},
    sync::{Arc, Barrier},
};
use variant1_workbench_files::rename;

#[test]
fn rename_handles_unicode_directories_and_case_only_names() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("notes 東京");
    let b = dir.path().join("Notes 東京");
    fs::create_dir(&a)?;
    fs::write(a.join("内容"), b"test")?;
    rename(&a, &b)?;
    assert_eq!(fs::read(b.join("内容"))?, b"test");
    assert_eq!(
        fs::read_dir(dir.path())?.next().unwrap()?.file_name(),
        b.file_name().unwrap()
    );
    assert_eq!(rename(&b, &b).unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn two_names_for_one_inode_are_distinct_destinations() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::write(&a, b"test")?;
    fs::hard_link(&a, &b)?;
    assert_eq!(rename(&a, &b).unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert!(a.exists() && b.exists());
    Ok(())
}

#[test]
fn race_for_one_destination_publishes_once() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("dest");
    let all = Arc::new(Barrier::new(8));
    let mut threads = vec![];
    for id in 0..8u8 {
        let source = dir.path().join(id.to_string());
        fs::write(&source, [id])?;
        let to = target.clone();
        let start = all.clone();
        threads.push(std::thread::spawn(move || {
            start.wait();
            (rename(&source, &to), source, id)
        }));
    }
    let bytes = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect::<Vec<_>>();
    let mut wins = 0;
    for (result, source, id) in bytes {
        if let Err(err) = result {
            assert_eq!(err.kind(), ErrorKind::AlreadyExists);
            assert_eq!(fs::read(source)?, [id]);
        } else {
            wins += 1;
            assert_eq!(fs::read(&target)?, [id]);
            assert!(!source.exists());
        }
    }
    assert_eq!(wins, 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn dangling_links_are_never_available_names() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("a");
    let target = dir.path().join("b");
    fs::write(&source, b"held")?;
    std::os::unix::fs::symlink("missing", &target)?;
    assert_eq!(
        rename(&source, &target).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_link(target)?, std::path::Path::new("missing"));
    assert_eq!(fs::read(source)?, b"held");
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn copy_permissions_and_attributes_preserves_staged_text() -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
    use variant1_workbench_files::copy_metadata;
    let dir = tempfile::tempdir()?;
    let a = dir.path().join("source");
    let b = dir.path().join("stage");
    fs::write(&a, b"original text")?;
    fs::write(&b, b"staged")?;
    let source = fs::File::open(&a)?;
    let stage = fs::OpenOptions::new().read(true).write(true).open(&b)?;
    assert!(copy_metadata(&source, &source).is_err());
    source.set_permissions(fs::Permissions::from_mode(0o4640))?;
    assert!(copy_metadata(&source, &stage).is_err());
    source.set_permissions(fs::Permissions::from_mode(0o640))?;
    let key = c"user.variant1-test";
    let data = b"custom";
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::fsetxattr(
            source.as_raw_fd(),
            key.as_ptr(),
            data.as_ptr().cast(),
            data.len(),
            0,
            0,
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::fsetxattr(
            source.as_raw_fd(),
            key.as_ptr(),
            data.as_ptr().cast(),
            data.len(),
            0,
        )
    };
    assert_eq!(result, 0, "{}", io::Error::last_os_error());
    copy_metadata(&source, &stage)?;
    assert_eq!(stage.metadata()?.permissions().mode() & 0o7777, 0o640);
    let mut bytes = [0u8; 6];
    #[cfg(target_os = "macos")]
    let n = unsafe {
        libc::fgetxattr(
            stage.as_raw_fd(),
            key.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            0,
            0,
        )
    };
    #[cfg(target_os = "linux")]
    let n = unsafe {
        libc::fgetxattr(
            stage.as_raw_fd(),
            key.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    assert_eq!(n, 6);
    assert_eq!(&bytes, data);
    assert_eq!(fs::read(&a)?, b"original text");
    assert_eq!(fs::read(&b)?, b"staged");
    fs::hard_link(&b, dir.path().join("alias"))?;
    assert!(copy_metadata(&source, &stage).is_err());
    Ok(())
}
