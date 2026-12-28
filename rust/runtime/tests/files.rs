use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use variant1_runtime::artifacts::ArtifactStore;
use variant1_runtime::files::{error_code, Files, PatchAuthorization};

struct Project {
    _temp: TempDir,
    cwd: PathBuf,
    journal: PathBuf,
    artifacts: Arc<ArtifactStore>,
    files: Files,
}

impl Project {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let cwd = temp.path().join(if cfg!(windows) {
            "project $HOME"
        } else {
            "project $HOME "
        });
        fs::create_dir(&cwd)?;
        #[cfg(not(windows))]
        let cwd = cwd.canonicalize()?;
        let journal = temp.path().join("journal");
        let artifacts = Arc::new(ArtifactStore::open(temp.path().join("cas"))?);
        let files = Files::new(&cwd, artifacts.clone(), "chat")?;
        Ok(Self {
            _temp: temp,
            cwd,
            journal,
            artifacts,
            files,
        })
    }
    fn auth(&self, id: &str, args: &Value) -> Result<PatchAuthorization> {
        PatchAuthorization::approved(&self.journal, "chat", "run", "outer", id, id, args)
    }
    fn patch(&self, id: &str, args: Value) -> Result<Value> {
        self.files
            .apply_patch(&args, &self.auth(id, &args)?, &|| false)
    }
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn wal(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "json"))
}

fn search_fixture(project: &Project) -> Result<()> {
    let cwd = &project.cwd;
    for name in [
        "a/x/mid/y/report.txt",
        "a/x/mid/report.txt",
        "a/mid/report.txt",
        "generated/src/visible.txt",
        "nested/generated/tmp.txt",
        "nested/keep.log",
        "nested/other.log",
        "nested/hidden/private.txt",
    ] {
        let path = cwd.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"needle\r\n")?;
    }
    fs::write(
        cwd.join(".gitignore"),
        "generated/**\n!generated/src/\n!generated/src/visible.txt\n*.log\n",
    )?;
    fs::write(cwd.join("nested/.variant1ignore"), "!keep.log\nhidden/**\n")?;
    Ok(())
}

#[test]
fn trailing_double_star_and_multi_segment_globs_match_project_search_rules() -> Result<()> {
    let project = Project::new()?;
    search_fixture(&project)?;
    let files = &project.files;
    let list = files.glob(&json!({}))?;
    assert!(!list["result"].as_str().unwrap().contains("generated"));
    let results = files.grep(&json!({"pattern":"needle"}))?;
    let text = results["result"].as_str().unwrap();
    assert!(text.starts_with("5 match(es)"), "{text}");
    for name in ["visible.txt", "other.log", "private.txt"] {
        assert!(!text.contains(name));
    }
    for name in ["keep.log", "tmp.txt"] {
        assert!(text.contains(name));
    }
    let nested = files.grep(&json!({"path":"generated/src","pattern":"needle"}));
    assert_eq!(error_code(&nested.unwrap_err()), "search_root_excluded");
    let selected = files.glob(&json!({"pattern":"a/**/mid/**/report.txt"}))?;
    let text = selected["result"].as_str().unwrap();
    assert!(text.starts_with("2 match(es)"), "{text}");
    assert!(!text.contains(&project.cwd.join("a/x/mid/report.txt").display().to_string()));
    Ok(())
}

#[test]
fn malformed_actions_and_ambiguous_source_hashes_cannot_trigger_writes() -> Result<()> {
    let project = Project::new()?;
    fs::write(project.cwd.join("x"), "before")?;
    for action in [json!(12), json!(true), json!({"type":"write"})] {
        let args = json!({"changes":[{"path":"other","content":"first"},{"path":"x","content":"after","action":action}]});
        assert!(project.patch("invalid", args).is_err());
    }
    let args = json!({"path":"x","content":"after"});
    let auth = project
        .auth("conflict", &args)?
        .expect_hash("x", &sha(b"before"))?
        .expect_hash("nonexistent/../x", &sha(b"old"))?;
    assert!(project.files.apply_patch(&args, &auth, &|| false).is_err());
    assert_eq!(fs::read_to_string(project.cwd.join("x"))?, "before");
    assert!(!project.cwd.join("other").exists());
    assert!(wal(&project.journal).is_none());
    Ok(())
}

#[test]
fn glob_and_grep_share_ignore_precedence_and_exclude_the_internal_journal() -> Result<()> {
    let project = Project::new()?;
    let cwd = &project.cwd;
    let files = Files::new(cwd, project.artifacts.clone(), "chat")?
        .with_journal_root(cwd.join("journal"))?;
    fs::write(cwd.join(".gitignore"), "cache/\n*.log\nsrc/ignored.txt\n")?;
    fs::write(cwd.join(".variant1ignore"), "!save.log\n!cache/kept.log\n")?;
    for file in [
        "src/top.ts",
        "src/deep/nested.ts",
        "alpha.py",
        "alpha_py.txt",
        "src/save.log",
        "src/hide.log",
        "src/ignored.txt",
        "node_modules/hidden",
        "cache/kept.log",
        "journal/receipt",
    ] {
        let path = cwd.join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, "needle\n")?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(cwd.join("alpha.py"), cwd.join("alias.py"))?;

    let listing = files.glob(&json!({}))?;
    let listing = listing["result"].as_str().unwrap();
    assert!(listing.contains("[dir] src"));
    assert!(!listing.contains("journal"));
    assert!(!listing.contains("cache"));
    assert!(!listing.contains("node_modules"));
    for (pattern, count) in [
        ("*.py", 1),
        ("src/**/*.ts", 2),
        ("src/*.ts", 1),
        ("**/*", 7),
    ] {
        let result = files.glob(&json!({"pattern":pattern}))?;
        let text = result["result"].as_str().unwrap();
        assert!(text.starts_with(&format!("{count} match(es)")), "{text}");
    }
    let nested = files.grep(&json!({"path":"src","pattern":"needle"}))?;
    let text = nested["result"].as_str().unwrap();
    assert!(text.starts_with("3 match(es)"));
    assert!(text.contains("save.log"));
    assert!(!text.contains("ignored.txt"));
    let filtered = files.grep(&json!({"pattern":"needle","glob":"**/*.ts"}))?;
    assert!(filtered["display"]
        .as_str()
        .unwrap()
        .starts_with("2 match(es)"));
    assert!(files.read_file(&json!({"path":"journal/receipt"})).is_err());
    Ok(())
}

#[test]
fn ignore_rules_match_the_shared_frontend_and_backend_cases() -> Result<()> {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../worker/tests/fixtures/ignore_conformance.json"
    ))?;
    let project = Project::new()?;
    for (index, case) in cases.iter().enumerate() {
        let root = project.cwd.join(format!("case{index}"));
        let path = root.join(case["path"].as_str().unwrap());
        let directory = case["directory"] == true;
        if directory {
            fs::create_dir_all(&path)?;
        } else {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, b"sample")?;
        }
        let rules: Vec<String> = serde_json::from_value(case["patterns"].clone())?;
        fs::write(root.join(".gitignore"), rules.join("\n"))?;
        let pattern = if directory { "" } else { "**/*" };
        let answer = project
            .files
            .glob(&json!({"path":root,"pattern":pattern}))?;
        let needle = if directory {
            "[dir] folder".into()
        } else {
            path.components().collect::<PathBuf>().display().to_string()
        };
        assert_eq!(
            !answer["result"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line == needle),
            case["ignored"],
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn unicode_globs_use_codepoints_and_ignore_patterns_use_casefolding() -> Result<()> {
    let project = Project::new()?;
    for name in ["STRASSE.txt", "я.txt", "😌.txt", "word.py", "{one,two}"] {
        fs::write(project.cwd.join(name), b"sample")?;
    }
    fs::write(
        project.cwd.join(".gitignore"),
        "Straße.txt\nЯ.txt\n*.{txt,py}\n",
    )?;
    let listed = project.files.glob(&json!({"pattern":"**/*"}))?;
    let listed = listed["result"].as_str().unwrap();
    assert!(!listed.contains("STRASSE.txt"));
    assert!(!listed.contains("я.txt"));
    assert!(listed.contains("word.py"));
    for (pattern, expected) in [("?.txt", "😌.txt"), ("{one,two}", "{one,two}")] {
        let value = project.files.glob(&json!({"pattern":pattern}))?;
        assert!(value["result"].as_str().unwrap().ends_with(expected));
    }
    Ok(())
}

#[test]
fn missing_project_cannot_redirect_relative_calls_or_recreate_the_project() -> Result<()> {
    let project = Project::new()?;
    let moved = project.cwd.with_file_name("renamed");
    fs::rename(&project.cwd, &moved)?;
    fs::write(moved.join("marker"), b"correct")?;
    let result = project.patch("invalid", json!({"path":"other","content":"no"}));
    assert_eq!(error_code(&result.unwrap_err()), "project_root_unavailable");
    assert!(!project.cwd.exists());
    let files = Files::new(&project.cwd, project.artifacts.clone(), "chat")?;
    assert_eq!(
        files.read_file(&json!({"path":moved.join("marker")}))?["result"],
        "correct"
    );
    let result = files.glob(&json!({"pattern":"**/*"}));
    assert_eq!(error_code(&result.unwrap_err()), "project_root_unavailable");
    Ok(())
}

#[cfg(windows)]
#[test]
fn posix_absolute_spelling_without_a_drive_stays_relative_to_windows_project() -> Result<()> {
    let project = Project::new()?;
    fs::write(project.cwd.join("marker"), b"correct")?;
    assert_eq!(
        project.files.read_file(&json!({"path":"/marker"}))?["result"],
        "correct"
    );
    Ok(())
}

#[test]
fn grep_python_anchors_backreferences_and_lookaround_have_explicit_limits() -> Result<()> {
    let project = Project::new()?;
    let path = project.cwd.join("sample");
    fs::write(&path, "alpha beta\nalpha alpha\n\nİ\nı\nsample\n")?;
    let search = |pattern: &str| {
        project
            .files
            .grep(&json!({"path":path,"pattern":pattern,"pattern_mode":"regex"}))
    };
    for (pattern, count) in [
        ("^$", 1),
        ("^alpha(?= beta)", 1),
        ("(?<=alpha )beta$", 1),
        (r"(\w+) \1", 1),
        (r"(?P<w>\w+) (?P=w)", 1),
        ("(?i)^i$", 2),
        ("^(?>alpha) ", 2),
        (r"^\N{LATIN SMALL LETTER A}lpha", 2),
        (r"^[\N{LATIN SMALL LETTER S}]ample$", 1),
    ] {
        let result = search(pattern)?;
        assert!(
            result["result"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{count} match(es)")),
            "{pattern}: {result}"
        );
    }
    assert!(search(r"\N{INVALID CHARACTER}").is_err());
    assert!(search(r"\N{LATIN SMALL LETTER S").is_err());
    fs::write(&path, "x".repeat(140_000))?;
    assert_eq!(
        error_code(&search("(?=x)").unwrap_err()),
        "regex_limit_exceeded"
    );
    assert!(search("x+$")?["result"]
        .as_str()
        .unwrap()
        .starts_with("1 match(es)"));
    assert_eq!(
        error_code(&search(&"(".repeat(20_000)).unwrap_err()),
        "regex_limit_exceeded"
    );
    fs::write(&path, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaa?")?;
    assert_eq!(
        error_code(&search("^(a|aa)*(?>!)").unwrap_err()),
        "regex_limit_exceeded"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn committed_cleanup_io_failure_is_reported_and_retried_without_reapplying() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let project = Project::new()?;
    let path = project.cwd.join("target");
    fs::write(&path, b"v1")?;
    let args = json!({"path":"target","find":"v1","replace":"extra-v1"});
    let auth = project.auth("once", &args)?;
    let result = project.files.apply_patch(&args, &auth, &|| {
        if fs::read_to_string(&path).ok().as_deref() == Some("extra-v1") {
            fs::set_permissions(&project.cwd, fs::Permissions::from_mode(0o500)).unwrap();
        }
        false
    });
    fs::set_permissions(&project.cwd, fs::Permissions::from_mode(0o700))?;
    assert!(result?["display"]
        .as_str()
        .unwrap()
        .contains("cleanup is pending"));
    let journal: Value = serde_json::from_slice(&fs::read(wal(&project.journal).unwrap())?)?;
    assert_eq!(journal["state"], "committed");
    project.files.apply_patch(&args, &auth, &|| false)?;
    assert_eq!(fs::read_to_string(path)?, "extra-v1");
    assert!(wal(&project.journal).is_none());
    Ok(())
}

#[test]
fn grep_distinguishes_literal_regex_fallback_unicode_and_result_limits() -> Result<()> {
    let project = Project::new()?;
    let files = &project.files;
    fs::write(
        project.cwd.join("sample"),
        "[Unclosed\r[UNCLOSED\r\nabc.def\nabcXdef\nनमस्ते\n",
    )?;
    for (mode, pattern, count) in [
        ("auto", "[unclosed", 2),
        ("literal", "abc.def", 1),
        ("regex", "^abc.def$", 2),
        ("literal", "नमस्ते", 1),
    ] {
        let result = files.grep(&json!({"pattern_mode":mode,"pattern":pattern}))?;
        assert!(result["result"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{count} match(es)")));
    }
    let err = files
        .grep(&json!({"pattern":"[unclosed","pattern_mode":"regex"}))
        .unwrap_err();
    assert_eq!(error_code(&err), "invalid_regex");
    let limited = files.grep(&json!({"pattern":"abc","limit":1}))?;
    let text = limited["result"].as_str().unwrap();
    assert!(text.contains("result limit reached"));
    assert!(text.contains(":3: abc.def"));
    assert!(!text.contains("abcXdef"));
    let exact = files.grep(&json!({"pattern":"[Unclosed","case_sensitive":true}))?;
    assert!(exact["result"].as_str().unwrap().starts_with("1 match(es)"));
    Ok(())
}

#[test]
fn grep_reports_bounded_omissions_and_requires_exact_path_for_larger_searches() -> Result<()> {
    let project = Project::new()?;
    let files = &project.files;
    let data = [vec![b'x'; 2_000_000], b"\rneedle\r\n".to_vec()].concat();
    fs::write(project.cwd.join("large.txt"), &data)?;
    fs::write(project.cwd.join("ignored.bin"), vec![0; data.len()])?;
    let result = files.grep(&json!({"pattern":"needle"}))?;
    let text = result["result"].as_str().unwrap();
    assert!(
        text.contains("Search incomplete. Skipped 1 over the 2,000,000-byte limit ('large.txt')")
    );
    assert!(!text.contains("ignored.bin"));
    assert!(files
        .grep(&json!({"pattern":"needle","max_file_bytes":data.len()}))
        .is_err());
    let exact =
        files.grep(&json!({"path":"large.txt","pattern":"needle","max_file_bytes":data.len()}))?;
    assert!(exact["result"].as_str().unwrap().contains(":2: needle"));
    assert!(files
        .grep(&json!({"path":"large.txt","pattern":"needle","max_file_bytes":67_108_865}))
        .is_err());
    Ok(())
}

#[test]
fn long_reads_directory_traversal_and_contended_patch_lock_honor_cancellation() -> Result<()> {
    use std::cell::Cell;
    let project = Project::new()?;
    let files = &project.files;
    let calls = Cell::new(0);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() == 4
    };
    fs::write(project.cwd.join("data"), vec![b'x'; 700_000])?;
    fs::write(project.cwd.join("second"), b"")?;
    let read = files.read_file_cancellable(&json!({"path":"data"}), &cancelled);
    assert_eq!(error_code(&read.unwrap_err()), "cancelled");
    calls.set(0);
    let search = files.grep_cancellable(&json!({"path":"data","pattern":"xx"}), &cancelled);
    assert_eq!(error_code(&search.unwrap_err()), "cancelled");
    calls.set(0);
    let listing = files.glob_cancellable(&json!({}), &cancelled);
    assert_eq!(error_code(&listing.unwrap_err()), "cancelled");
    fs::create_dir(&project.journal)?;
    let lock = fs::File::create(project.journal.join(".variant1-patch.lock"))?;
    lock.lock()?;
    let args = json!({"path":"third","content":"never"});
    calls.set(0);
    let patch = files.apply_patch(&args, &project.auth("cancel", &args)?, &cancelled);
    assert_eq!(error_code(&patch.unwrap_err()), "cancelled");
    assert!(!project.cwd.join("third").exists());
    assert!(wal(&project.journal).is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn publication_and_rollback_preserve_permissions_and_mac_extended_attributes() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new()?;
    let path = project.cwd.join("script");
    fs::write(&path, "original")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751))?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let file = fs::File::open(&path)?;
        let status = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"com.variant1.test".as_ptr(),
                b"x".as_ptr().cast(),
                1,
                0,
                0,
            )
        };
        assert_eq!(status, 0);
    }
    for commit in [false, true] {
        let args = json!({"path":"script","content":"new"});
        let auth = project.auth(if commit { "keep" } else { "undo" }, &args)?;
        let result = project.files.apply_patch(&args, &auth, &|| {
            !commit && fs::read_to_string(&path).ok().as_deref() == Some("new")
        });
        assert_eq!(result.is_ok(), commit);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o751);
        assert_eq!(
            fs::read_to_string(&path)?,
            if commit { "new" } else { "original" }
        );
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            let file = fs::File::open(&path)?;
            let mut value = [0_u8; 1];
            let n = unsafe {
                libc::fgetxattr(
                    file.as_raw_fd(),
                    c"com.variant1.test".as_ptr(),
                    value.as_mut_ptr().cast(),
                    1,
                    0,
                    0,
                )
            };
            assert_eq!(n, 1);
            assert_eq!(&value, b"x");
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_posix_acl_v2(
    user_perm: u16,
    extra_uid: u32,
    extra_perm: u16,
    group_perm: u16,
    mask_perm: u16,
    other_perm: u16,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + 5 * 8);
    buf.extend_from_slice(&2_u32.to_ne_bytes());
    for (tag, perm, id) in [
        (0x01_u16, user_perm, u32::MAX),
        (0x02_u16, extra_perm, extra_uid),
        (0x04_u16, group_perm, u32::MAX),
        (0x10_u16, mask_perm, u32::MAX),
        (0x20_u16, other_perm, u32::MAX),
    ] {
        buf.extend_from_slice(&tag.to_ne_bytes());
        buf.extend_from_slice(&perm.to_ne_bytes());
        buf.extend_from_slice(&id.to_ne_bytes());
    }
    buf
}

#[cfg(target_os = "linux")]
fn linux_get_xattr(path: &Path, key: &std::ffi::CStr) -> Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(path)?;
    let len = unsafe { libc::fgetxattr(file.as_raw_fd(), key.as_ptr(), std::ptr::null_mut(), 0) };
    anyhow::ensure!(
        len >= 0,
        "fgetxattr({key:?}) failed: {}",
        std::io::Error::last_os_error()
    );
    let mut buf = vec![0_u8; len as usize];
    if !buf.is_empty() {
        let got = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                key.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        anyhow::ensure!(
            got == len,
            "fgetxattr({key:?}) read mismatch: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(buf)
}

#[cfg(target_os = "linux")]
fn linux_set_xattr(path: &Path, key: &std::ffi::CStr, value: &[u8]) -> Result<()> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(path)?;
    let ptr = if value.is_empty() {
        std::ptr::null()
    } else {
        value.as_ptr().cast()
    };
    let rc = unsafe { libc::fsetxattr(file.as_raw_fd(), key.as_ptr(), ptr, value.len(), 0) };
    anyhow::ensure!(
        rc == 0,
        "fsetxattr({key:?}) failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn linux_publication_and_cancellation_preserve_mode_mtime_xattrs_and_posix_acl() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    let pinned_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for (mode, user_perm, group_perm, mask_perm, other_perm) in [
        (0o751_u32, 7_u16, 5_u16, 5_u16, 1_u16),
        (0o400_u32, 4_u16, 0_u16, 0_u16, 0_u16),
    ] {
        let project = Project::new()?;
        let path = project.cwd.join(format!("target-{mode:o}"));
        fs::write(&path, "original")?;

        let acl = linux_posix_acl_v2(user_perm, 65534, 4, group_perm, mask_perm, other_perm);
        linux_set_xattr(&path, c"user.variant1.tag", b"alpha")?;
        linux_set_xattr(&path, c"user.variant1.empty", b"")?;
        linux_set_xattr(&path, c"user.variant1.utf8", "東京".as_bytes())?;
        linux_set_xattr(&path, c"system.posix_acl_access", &acl)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        fs::File::options()
            .read(true)
            .open(&path)?
            .set_modified(pinned_mtime)?;

        let expected_acl = linux_get_xattr(&path, c"system.posix_acl_access")?;
        let cancel_args = json!({"path": path, "content": "cancelled-write"});
        let cancel_auth = project.auth("cancel", &cancel_args)?;
        let cancelled = project.files.apply_patch(&cancel_args, &cancel_auth, &|| {
            fs::read_to_string(&path).ok().as_deref() == Some("cancelled-write")
        });
        assert_eq!(error_code(&cancelled.unwrap_err()), "cancelled");
        assert_eq!(fs::read_to_string(&path)?, "original");
        let cancel_meta = fs::metadata(&path)?;
        assert_eq!(cancel_meta.permissions().mode() & 0o7777, mode);
        assert_eq!(cancel_meta.modified()?, pinned_mtime);
        assert_eq!(linux_get_xattr(&path, c"user.variant1.tag")?, b"alpha");
        assert_eq!(linux_get_xattr(&path, c"user.variant1.empty")?, b"");
        assert_eq!(
            linux_get_xattr(&path, c"user.variant1.utf8")?,
            "東京".as_bytes()
        );
        assert_eq!(
            linux_get_xattr(&path, c"system.posix_acl_access")?,
            expected_acl
        );

        let commit_args = json!({"path": path, "content": "committed-write"});
        let commit_auth = project.auth("commit", &commit_args)?;
        project
            .files
            .apply_patch(&commit_args, &commit_auth, &|| false)?;
        assert_eq!(fs::read_to_string(&path)?, "committed-write");
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o7777, mode);
        assert_eq!(linux_get_xattr(&path, c"user.variant1.tag")?, b"alpha");
        assert_eq!(linux_get_xattr(&path, c"user.variant1.empty")?, b"");
        assert_eq!(
            linux_get_xattr(&path, c"user.variant1.utf8")?,
            "東京".as_bytes()
        );
        assert_eq!(
            linux_get_xattr(&path, c"system.posix_acl_access")?,
            expected_acl
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn linux_crash_recovery_preserves_xattrs_acl_mode_and_mtime() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    let project = Project::new()?;
    let first = project.cwd.join("first");
    fs::write(&first, "original")?;

    let acl = linux_posix_acl_v2(7, 65534, 4, 5, 5, 1);
    linux_set_xattr(&first, c"user.variant1.crash", b"keep-me")?;
    linux_set_xattr(&first, c"system.posix_acl_access", &acl)?;
    fs::set_permissions(&first, fs::Permissions::from_mode(0o751))?;
    let pinned_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .read(true)
        .open(&first)?
        .set_modified(pinned_mtime)?;
    let expected_acl = linux_get_xattr(&first, c"system.posix_acl_access")?;

    let args = json!({
        "changes": [
            {"path": "first", "content": "published"},
            {"path": "second", "content": "later"}
        ]
    });
    let auth = project.auth("crash-xattr", &args)?;
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        project.files.apply_patch(&args, &auth, &|| {
            if fs::read_to_string(&first).ok().as_deref() == Some("published") {
                panic!("interrupted after first publication");
            }
            false
        })
    }));
    assert!(crashed.is_err());

    assert_eq!(Files::recover_patches(&project.journal)?, 1);
    assert_eq!(fs::read_to_string(&first)?, "original");
    assert!(!project.cwd.join("second").exists());
    let recovered_meta = fs::metadata(&first)?;
    assert_eq!(recovered_meta.permissions().mode() & 0o7777, 0o751);
    assert_eq!(recovered_meta.modified()?, pinned_mtime);
    assert_eq!(linux_get_xattr(&first, c"user.variant1.crash")?, b"keep-me");
    assert_eq!(
        linux_get_xattr(&first, c"system.posix_acl_access")?,
        expected_acl
    );
    Ok(())
}

#[test]
fn complete_reads_and_windows_preserve_line_endings_hashes_and_literal_paths() -> Result<()> {
    let project = Project::new()?;
    let path = project.cwd.join(if cfg!(windows) {
        "literal $HOME"
    } else {
        "literal $HOME "
    });
    let raw = b"first\rsecond\r\nthird\xff\n";
    fs::write(&path, raw)?;
    let text = String::from_utf8_lossy(raw);
    let ret = project.files.read_file(&json!({"path":path}))?;
    assert_eq!(ret["result"], text.as_ref());
    assert_eq!(ret["receipt_metadata"]["source_sha256"], sha(raw));
    assert_eq!(ret["receipt_metadata"]["full_sha256"], sha(text.as_bytes()));
    let window = project
        .files
        .read_file(&json!({"path":path,"offset":2,"limit":1}))?;
    assert_eq!(window["result"]["text"], "second\r\n");
    assert_eq!(window["result"]["total_lines"], 3);
    assert_eq!(window["result"]["next_offset"], 3);
    assert_eq!(window["result"]["complete_file"], false);
    assert!(project
        .files
        .read_file(&json!({"path":path,"offset":4}))
        .is_err());
    fs::write(&path, b"")?;
    let empty = project.files.read_file(&json!({"path":path,"offset":1}))?;
    assert_eq!(empty["result"]["end"], 0);
    assert_eq!(empty["result"]["complete_file"], true);
    fs::write(&path, b"\r\n\n\r")?;
    let blank = project.files.read_file(&json!({"path":path,"limit":1}))?;
    assert_eq!(blank["result"]["text"], "\r\n");
    assert!(blank["display"]
        .as_str()
        .unwrap()
        .contains("3):\n\n[Showing lines 1-1 of 3."));
    Ok(())
}

#[test]
fn long_file_projection_spills_the_complete_decoded_payload_to_scoped_cas() -> Result<()> {
    let project = Project::new()?;
    let text = "छ".repeat(400_000);
    fs::write(project.cwd.join("big"), &text)?;
    let ret = project.files.read_file(&json!({"path":"big"}))?;
    assert_eq!(ret["receipt_metadata"]["display_truncated"], true);
    assert_eq!(ret["receipt_metadata"]["display_bytes"], 7998);
    assert_eq!(ret["receipt_metadata"]["programmatic_complete"], true);
    assert_eq!(ret["result"]["complete_file"], true);
    let key = ret["result"]["artifact_ref"].as_str().unwrap();
    assert_eq!(
        project.artifacts.read_bytes_scoped(key, "chat")?,
        text.as_bytes()
    );
    assert!(project.artifacts.read_bytes_scoped(key, "other").is_err());
    assert!(ret["display"]
        .as_str()
        .unwrap()
        .contains("displayed line prefix is truncated"));
    let window = project.files.read_file(&json!({"path":"big","limit":1}))?;
    assert_eq!(window["result"]["complete_file"], false);
    assert_eq!(window["receipt_metadata"]["programmatic_complete"], false);
    fs::write(project.cwd.join("bad"), vec![0xff; 5_400_000])?;
    let err = project.files.read_file(&json!({"path":"bad"})).unwrap_err();
    assert_eq!(
        error_code(&err),
        "decoded_complete_read_exceeds_artifact_limit"
    );
    Ok(())
}

#[test]
fn repeated_path_batch_preserves_exact_utf8_and_its_durable_receipt() -> Result<()> {
    let project = Project::new()?;
    let file = project.cwd.join("x");
    fs::write(&file, "old old\r\n")?;
    fs::write(project.cwd.join("delete"), "obsolete")?;
    let args = json!({"changes":[
        {"path":"x","find":"old","replace":"new","count":1,"expected_matches":2},
        {"path":"x","find":"old","replace":"two","expected_matches":1},
        {"path":"new/f","action":"create","content":"नमस्ते"},
        {"path":"delete","action":"delete"}
    ]});
    let auth = project
        .auth("call", &args)?
        .expect_hash("x", &sha(b"old old\r\n"))?;
    let first = project.files.apply_patch(&args, &auth, &|| false)?;
    assert_eq!(fs::read_to_string(&file)?, "new two\r\n");
    assert_eq!(fs::read_to_string(project.cwd.join("new/f"))?, "नमस्ते");
    assert!(!project.cwd.join("delete").exists());
    assert!(wal(&project.journal).is_none());
    let receipt = &first["receipt_metadata"];
    assert_eq!(receipt["broker_operation"]["nested_call_id"], "call");
    assert_eq!(receipt["files"][0]["before_sha256"], sha(b"old old\r\n"));
    assert_eq!(receipt["files"][0]["after_sha256"], sha(b"new two\r\n"));
    fs::write(&file, b"editor save")?;
    let reopened = Files::new(&project.cwd, project.artifacts.clone(), "chat")?;
    assert_eq!(reopened.apply_patch(&args, &auth, &|| false)?, first);
    assert_eq!(fs::read(&file)?, b"editor save");
    let changed = json!({"path":"x","content":"overwrite"});
    assert_eq!(
        error_code(
            &reopened
                .apply_patch(&changed, &auth, &|| false)
                .unwrap_err()
        ),
        "patch_not_authorized"
    );
    assert_eq!(
        error_code(&project.patch("call", changed).unwrap_err()),
        "idempotency_conflict"
    );
    Ok(())
}

#[test]
fn stale_preconditions_match_counts_and_encoding_fail_before_writes() -> Result<()> {
    let project = Project::new()?;
    let file = project.cwd.join("x");
    fs::write(&file, b"item item")?;
    let args = json!({"changes":[{"path":"other","content":"not applied"},{"path":"x","find":"item","replace":"new","expected_matches":1}]});
    assert_eq!(
        error_code(&project.patch("invalid", args).unwrap_err()),
        "patch_match_count_mismatch"
    );
    assert!(!project.cwd.join("other").exists());
    let args = json!({"change":{"path":"x","content":"new"}});
    let stale = project
        .auth("stale", &args)?
        .expect_hash("x", &sha(b"old"))?;
    assert_eq!(
        error_code(
            &project
                .files
                .apply_patch(&args, &stale, &|| false)
                .unwrap_err()
        ),
        "file_precondition_failed"
    );
    assert_eq!(fs::read(&file)?, b"item item");
    fs::write(&file, b"item\xff")?;
    let bad = json!({"path":"x","find":"item","replace":"new"});
    assert_eq!(
        error_code(&project.patch("bad", bad).unwrap_err()),
        "unsupported_file_encoding"
    );
    assert_eq!(fs::read(&file)?, b"item\xff");
    Ok(())
}

#[test]
fn cancellation_after_first_publication_rolls_back_without_harming_later_saves() -> Result<()> {
    for external in [false, true] {
        let project = Project::new()?;
        let file = project.cwd.join("first");
        fs::write(&file, "before")?;
        let args = json!({"changes":[{"path":"first","content":"published"},{"path":"folder/other","content":"pending"}]});
        let auth = project.auth("cancel", &args)?;
        let result = project.files.apply_patch(&args, &auth, &|| {
            if fs::read_to_string(&file).as_deref().ok() == Some("published") {
                if external {
                    fs::write(&file, "newer save").unwrap();
                }
                true
            } else {
                false
            }
        });
        let code = error_code(&result.unwrap_err());
        if external {
            assert_eq!(code, "unknown_effect");
            let path = wal(&project.journal).unwrap();
            let saved = fs::read(&path)?;
            let doc: Value = serde_json::from_slice(&saved)?;
            let backup = Path::new(doc["operations"][0]["backup"].as_str().unwrap());
            for _ in 0..2 {
                assert_eq!(Files::recover_patches(&project.journal)?, 0);
                assert_eq!(fs::read_to_string(&file)?, "newer save");
                assert_eq!(fs::read_to_string(backup)?, "before");
                assert_eq!(fs::read(&path)?, saved);
                let err = project
                    .patch("new", json!({"path":"first","content":"later"}))
                    .unwrap_err();
                assert_eq!(error_code(&err), "needs_reconciliation");
                #[cfg(any(windows, target_os = "macos"))]
                {
                    let alternate = project
                        .patch("alias", json!({"path":"FIRST","content":"later"}))
                        .unwrap_err();
                    assert_eq!(error_code(&alternate), "needs_reconciliation");
                }
            }
            project.patch("unrelated", json!({"path":"unrelated","content":"safe"}))?;
            assert_eq!(fs::read_to_string(&file)?, "newer save");
        } else {
            assert_eq!(code, "cancelled");
            assert_eq!(fs::read_to_string(&file)?, "before");
            assert!(!project.cwd.join("folder").exists());
            assert!(wal(&project.journal).is_none());
        }
    }
    Ok(())
}

#[test]
fn crash_recovery_checks_publication_identity_even_before_progress_is_flushed() -> Result<()> {
    let project = Project::new()?;
    let file = project.cwd.join("first");
    fs::write(&file, "original")?;
    let args = json!({"changes":[{"path":"first","content":"published"},{"path":"second","content":"later"}]});
    let auth = project.auth("crash", &args)?;
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        project.files.apply_patch(&args, &auth, &|| {
            if fs::read_to_string(&file).ok().as_deref() == Some("published") {
                panic!("interrupted after first publication");
            }
            false
        })
    }));
    assert!(crashed.is_err());
    let path = wal(&project.journal).unwrap();
    let mut document: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(document["state"], "committing");
    assert_eq!(document["schema"], "variant1.file-patch-rollback-wal.v3");
    document["applied_count"] = 0.into();
    fs::write(&path, serde_json::to_vec(&document)?)?;
    assert_eq!(Files::recover_patches(&project.journal)?, 1);
    assert_eq!(fs::read_to_string(file)?, "original");
    assert!(!project.cwd.join("second").exists());
    assert_eq!(
        error_code(
            &project
                .files
                .apply_patch(&args, &auth, &|| false)
                .unwrap_err()
        ),
        "needs_reconciliation"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_and_foreign_journal_entries_cannot_redirect_edits_or_cleanup() -> Result<()> {
    use std::os::unix::fs::symlink;
    let project = Project::new()?;
    let file = project.cwd.join("safe");
    fs::write(&file, "keep")?;
    symlink(&file, project.cwd.join("alias"))?;
    assert!(project
        .patch("alias", json!({"path":"alias","content":"no"}))
        .is_err());
    assert!(project.files.read_file(&json!({"path":"alias"})).is_err());
    fs::create_dir_all(&project.journal)?;
    let journal = json!({"schema":"variant1.file-patch-rollback-wal.v3","state":"committed","transaction_id":"bad",
        "operations":[{"path":file,"backup":file}]});
    fs::write(
        project.journal.join("bad.json"),
        serde_json::to_vec(&journal)?,
    )?;
    assert_eq!(Files::recover_patches(&project.journal)?, 1);
    assert_eq!(fs::read_to_string(file)?, "keep");
    assert!(fs::read_dir(&project.journal)?
        .flatten()
        .any(|f| f.path().extension().is_some_and(|x| x == "needs-review")));
    Ok(())
}

#[test]
fn explicit_create_never_overwrites_and_keyed_retry_keeps_the_first_receipt() -> Result<()> {
    let project = Project::new()?;
    let args = json!({"changes":[{"path":"note","action":"create","content":"hello"}]});
    let apply = |nested: &str, value: &Value| {
        let auth = PatchAuthorization::approved(
            &project.journal,
            "chat",
            "run",
            "outer",
            nested,
            "stable",
            value,
        )?;
        project.files.apply_patch(value, &auth, &|| false)
    };
    let original = apply("one", &args)?;
    fs::write(project.cwd.join("note"), "later")?;
    assert_eq!(apply("two", &args)?, original);
    let changed = json!({"path":"note","content":"another"});
    assert_eq!(
        error_code(&apply("three", &changed).unwrap_err()),
        "idempotency_conflict"
    );
    assert_eq!(
        error_code(&project.patch("other", args).unwrap_err()),
        "file_already_exists"
    );
    let collision = json!({"changes":[{"path":"fresh","content":"one"},{"path":"fresh","action":"create","content":"two"}]});
    assert_eq!(
        error_code(&project.patch("fresh", collision).unwrap_err()),
        "file_already_exists"
    );
    assert!(!project.cwd.join("fresh").exists());
    assert_eq!(fs::read_to_string(project.cwd.join("note"))?, "later");
    Ok(())
}

#[test]
fn interrupted_delete_keeps_staged_bytes_if_the_path_was_recreated() -> Result<()> {
    let project = Project::new()?;
    let target = project.cwd.join("remove-me");
    fs::write(&target, "original")?;
    let args = json!({"changes":[{"path":"remove-me","action":"delete"},{"path":"other","content":"later"}]});
    let auth = project.auth("cancel-delete", &args)?;
    let error = project
        .files
        .apply_patch(&args, &auth, &|| {
            if !target.exists() {
                fs::write(&target, "editor").unwrap();
                return true;
            }
            false
        })
        .unwrap_err();
    assert_eq!(error_code(&error), "unknown_effect");
    let path = wal(&project.journal).unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for _ in 0..2 {
        assert_eq!(Files::recover_patches(&project.journal)?, 0);
        assert_eq!(
            fs::read_to_string(doc["operations"][0]["deleted"].as_str().unwrap())?,
            "original"
        );
        assert_eq!(fs::read_to_string(&target)?, "editor");
    }
    fs::remove_file(&target)?;
    assert_eq!(Files::recover_patches(&project.journal)?, 1);
    assert_eq!(fs::read_to_string(&target)?, "original");
    assert!(!path.exists());
    Ok(())
}

#[test]
fn explicit_excluded_subroots_are_distinct_from_no_matches() -> Result<()> {
    let project = Project::new()?;
    fs::create_dir_all(project.cwd.join("target/hidden"))?;
    let args = json!({"path":"target/hidden","pattern":"missing"});
    for err in [
        project.files.glob(&args).unwrap_err(),
        project.files.grep(&args).unwrap_err(),
    ] {
        assert_eq!(error_code(&err), "search_root_excluded");
    }
    let miss = project.files.grep(&json!({"pattern":"missing"}))?;
    assert!(miss["result"]
        .as_str()
        .unwrap()
        .starts_with("No content matches"));
    Ok(())
}
