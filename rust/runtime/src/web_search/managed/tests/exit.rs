use super::*;
use crate::execution_store::paths::Owner;
use std::os::unix::fs::symlink;

fn prepare(kind: &'static str) -> Result<Fixture> {
    let fixture = Fixture::new(kind)?;
    let profile = fixture.dir.join("profile");
    let proof = Profile::new(&profile)?;
    let cfg = profile.join("config/tools.json");
    fs::create_dir_all(cfg.parent().unwrap())?;
    fs::write(cfg, json!({"web_search":fixture.cfg}).to_string())?;
    fs::create_dir_all(fixture.proof().parent().unwrap())?;
    let id = "e".repeat(64);
    fs::write(fixture.proof(), format!("{id}\n"))?;
    fixture.set_row(
        &json!({"Id":id, "Name":"/previous-name","State":{"Running":true},
        "Config":{"Labels":{"com.variant1.managed":"searxng","com.variant1.profile":proof.label}}}),
    )?;
    Ok(fixture)
}

fn run(f: &Fixture) -> Result<()> {
    cleanup::cleanup(
        &f.dir.join("profile"),
        true,
        |_| panic!("installed command read a source override"),
        || vec![f.runtime.clone()],
    )
}

#[test]
fn no_boot_no_record_no_config_lookup_or_runtime() -> Result<()> {
    let f = Fixture::new("docker")?;
    assert!(cleanup_after_exit(Path::new("relative"), true).is_err());
    for path in [f.dir.join("absent"), f.dir.join("profile")] {
        cleanup::cleanup(&path, false, |_| panic!(), || panic!())?;
    }
    assert!(!f.dir.join("profile/data").exists());
    assert!(!f.dir.join("absent").exists());
    Ok(())
}

#[test]
fn stops_once_by_exact_id_after_exit_and_preserves_evidence() -> Result<()> {
    for kind in ["docker", "podman"] {
        let f = prepare(kind)?;
        run(&f)?;
        run(&f)?;
        assert_eq!(f.row()?["State"]["Running"], false);
        let cid = "e".repeat(64);
        assert_eq!(f.calls("stop"), vec![json!(["stop", "--time", "2", cid])]);
        assert!(f.calls("run").is_empty() && f.calls("start").is_empty());
        assert_eq!(fs::read_to_string(f.proof())?.trim(), cid);
        assert!(!f
            .dir
            .join("profile/data/astb/kernel-cells.sqlite3")
            .exists());
    }
    Ok(())
}

#[test]
fn host_ownership_cancelled_configuration_and_missing_proof_stop_before_effect() -> Result<()> {
    let f = prepare("docker")?;
    let root = f.dir.join("profile");
    let astb = root.join("data/astb");
    fs::create_dir_all(&astb)?;
    for name in ["kernels.owner.lock", "kernel-cells.sqlite3.owner.lock"] {
        let _owner = Owner::acquire(&astb.join(name))?;
        assert!(run(&f).is_err());
    }
    let lease = Profile::new(&root)?.lock()?;
    assert!(run(&f).is_err());
    drop(lease);
    assert!(f.calls("container").is_empty());
    let original = f.row()?;
    for (key, value) in [
        ("/Config/Labels/com.variant1.profile", json!("other")),
        ("/Config/Labels/com.variant1.managed", json!("other")),
        ("/Id", json!("a".repeat(64))),
        ("/State/Running", json!("true")),
    ] {
        let mut row = original.clone();
        *row.pointer_mut(key).unwrap() = value;
        f.set_row(&row)?;
        assert!(run(&f).is_err());
    }
    f.set_row(&original)?;
    f.mode("switched")?;
    assert!(run(&f).is_err());
    assert!(f.calls("stop").is_empty());
    Ok(())
}

#[test]
fn malformed_ambiguous_and_foreign_configuration_never_selects_a_runtime() -> Result<()> {
    let f = prepare("docker")?;
    let root = f.dir.join("profile");
    let path = root.join("config/tools.json");
    let valid = fs::read(&path)?;
    for conf in [
        r#"{"web_search":{"searxng":{"managed":true,"managed":false}}}"#,
        r#"{"web_search":null}"#,
        r#"{"web_search":{"searxng":{"managed":1}}}"#,
        r#"{"web_search":{"searxng":{"managed":"yes"}}}"#,
        "not json",
    ] {
        fs::write(&path, conf)?;
        assert!(run(&f).is_err());
    }
    for conf in [
        json!({}),
        json!({"web_search":{"searxng":{"managed":false}}}),
        json!({"web_search":{"searxng":{"managed":true,"base_url":"https://example.invalid/"}}}),
    ] {
        fs::write(&path, conf.to_string())?;
        run(&f)?;
    }
    fs::write(&path, valid)?;
    fs::write(f.proof().with_file_name("podman.cid"), "d".repeat(64))?;
    assert!(run(&f).is_err());
    fs::remove_file(f.proof().with_file_name("podman.cid"))?;
    fs::write(f.proof(), "a".repeat(63))?;
    assert!(run(&f).is_err());
    fs::remove_file(f.proof())?;
    let other = f.dir.join("other");
    fs::write(&other, "e".repeat(64))?;
    symlink(&other, f.proof())?;
    assert!(run(&f).is_err());
    fs::remove_file(f.proof())?;
    fs::hard_link(&other, f.proof())?;
    assert!(run(&f).is_err());
    assert!(f.calls("stop").is_empty() && f.calls("container").is_empty());
    Ok(())
}

#[test]
fn source_overrides_only_for_explicit_absolute_configs_and_no_retry() -> Result<()> {
    let f = prepare("docker")?;
    let root = f.dir.join("profile");
    let path = root.join("config/tools.json");
    let supplied = f.dir.join("tools.json");
    fs::rename(&path, &supplied)?;
    run(&f)?;
    assert!(f.calls("container").is_empty());
    let execute = |name: &str, path: &Path| {
        cleanup::cleanup(
            &root,
            false,
            |k| (k == name).then(|| path.to_owned()),
            || vec![f.runtime.clone()],
        )
    };
    assert!(execute("VARIANT1_TOOLS_CONFIG", Path::new("relative")).is_err());
    assert!(execute("VARIANT1_CONFIG", Path::new("../config")).is_err());
    f.mode("refuse-stop")?;
    let refusal = execute("VARIANT1_TOOLS_CONFIG", &supplied).unwrap_err();
    assert_eq!(
        f.calls("stop").len(),
        1,
        "cleanup returned {refusal:#} after {} container inspections",
        f.calls("container").len()
    );
    assert_eq!(f.row()?["State"]["Running"], true);
    f.mode("ok")?;
    execute("VARIANT1_CONFIG", &f.dir)?;
    assert_eq!(f.calls("stop").len(), 2);
    assert_eq!(f.row()?["State"]["Running"], false);
    Ok(())
}
