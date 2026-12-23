use super::*;
use release::Asset;
use std::fs;

fn server() -> &'static str {
    if cfg!(windows) {
        "bin/llama-server.exe"
    } else {
        "bin/llama-server"
    }
}

fn fixture(bytes: &[u8], ext: &str) -> (Plan, File) {
    let mut archive = tempfile::tempfile().unwrap();
    archive.write_all(bytes).unwrap();
    let asset = Asset {
        name: format!("synthetic.{ext}"),
        size: bytes.len() as u64,
        hash: format!("{:x}", Sha256::digest(bytes)),
    };
    (
        Plan {
            backend: "cpu".into(),
            assets: vec![asset],
        },
        archive,
    )
}

fn zip(extra: &str) -> (Plan, File) {
    let mut output = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in [server(), extra] {
        output
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        output.write_all(b"synthetic").unwrap();
    }
    fixture(&output.finish().unwrap().into_inner(), "zip")
}

fn tar(alias: &str) -> (Plan, File) {
    use flate2::{write::GzEncoder, Compression};
    let mut output = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for name in [server(), "bin/lib.1"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(9);
        output
            .append_data(&mut header, name, &b"synthetic"[..])
            .unwrap();
    }
    let mut header = tar::Header::new_gnu();
    header.set_size(0);
    header.set_entry_type(tar::EntryType::Symlink);
    output.append_link(&mut header, "bin/lib", alias).unwrap();
    fixture(&output.into_inner().unwrap().finish().unwrap(), "tar.gz")
}

fn progress(plan: &Plan) -> Progress {
    Progress {
        cancel: Cancellation::default(),
        sender: watch::channel(Value::Null).0,
        total: plan.size(),
    }
}

fn run(dir: &Directory, (plan, file): (Plan, File)) -> Result<Installed> {
    publish::install(dir, &plan, vec![file], &progress(&plan), |path, _| {
        assert_eq!(fs::read(path)?, b"synthetic");
        verify::parse(b"version: 10679 (test)")
    })
}

#[test]
fn verifies_publishes_reuses_and_preserves_modified_build() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = Directory::open(temp.path(), false)?;
    let installed = run(&dir, zip("bin/library"))?;
    assert_eq!(installed.description()["backend"], "cpu");
    assert_eq!(installed.description()["tag"], tag());
    assert!(installed.binary().ends_with(server()));
    assert_eq!(run(&dir, zip("bin/library"))?.binary(), installed.binary());
    fs::write(installed.binary(), "tampered!")?;
    assert!(installed.validate(&|| false).is_err());
    let repaired = run(&dir, zip("bin/library"))?;
    assert_ne!(repaired.binary(), installed.binary());
    assert_eq!(fs::read(installed.binary())?, b"tampered!");
    assert_eq!(run(&dir, zip("bin/library"))?.binary(), repaired.binary());
    fs::write(repaired.binary().with_file_name("extra"), "unexpected")?;
    assert!(repaired.validate(&|| false).is_err());
    Ok(())
}

#[test]
fn tar_internal_aliases_are_materialized_and_checked() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = Directory::open(temp.path(), false)?;
    for dest in ["lib", "lib.2", "/tmp/lib", "../lib"] {
        assert!(run(&dir, tar(dest)).is_err(), "{dest}");
    }
    let installed = run(&dir, tar("lib.1"))?;
    let library = installed.binary().with_file_name("lib");
    assert!(library.symlink_metadata()?.is_file());
    assert_eq!(fs::read(library)?, b"synthetic");
    Ok(())
}

#[test]
fn rejects_ambiguous_and_outside_paths_before_probe() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = Directory::open(temp.path(), false)?;
    for extra in [
        "../file",
        "./../file",
        "a/../b",
        "/outside",
        "C:/file",
        "bin\\lib",
        "AUX.dll",
        "manifest.json",
        if cfg!(windows) {
            "bin/LLAMA-SERVER.EXE"
        } else {
            "bin/LLAMA-SERVER"
        },
        "llama-server.exe",
        "bin/lib.",
    ] {
        let (plan, file) = zip(extra);
        assert!(
            publish::install(&dir, &plan, vec![file], &progress(&plan), |_, _| panic!(
                "{extra}"
            ))
            .is_err()
        );
    }
    assert!(!temp.path().join(tag()).exists());
    Ok(())
}

#[test]
fn rejection_cancellation_and_tree_drift_never_publish() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = Directory::open(temp.path(), false)?;
    for mode in 0..6 {
        let (mut plan, file) = zip("bin/library");
        let status = progress(&plan);
        match mode {
            0 => plan.assets[0].hash.clear(),
            1 => plan.assets[0].size += 1,
            2 => status.cancel.cancel(),
            _ => (),
        }
        let failed = publish::install(&dir, &plan, vec![file], &status, |path, _| {
            match mode {
                3 => status.cancel.cancel(),
                4 => fs::write(path.with_file_name("library"), b"modified!")?,
                5 => anyhow::bail!("unexpected version"),
                _ => panic!("unverified input"),
            }
            Ok(format!("version: {}", tag()))
        });
        assert!(failed.is_err());
        assert!(!temp.path().join(tag()).exists());
    }
    assert_eq!(fs::read_dir(temp.path().join(".staging"))?.count(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn installed_paths_reject_links() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let dir = Directory::open(temp.path(), false)?;
    fs::create_dir(dir.path.join(tag()))?;
    symlink(&dir.path, dir.path.join(tag()).join("cpu"))?;
    assert!(run(&dir, zip("bin/library")).is_err());
    fs::remove_file(dir.path.join(tag()).join("cpu"))?;
    let installed = run(&dir, zip("bin/library"))?;
    let link = installed.binary().with_file_name("library");
    fs::remove_file(&link)?;
    symlink(installed.binary(), link)?;
    assert!(installed.validate(&|| false).is_err());
    Ok(())
}

#[test]
fn matches_exact_tag_and_does_not_expose_untrusted_output() {
    for bytes in [
        "version: 10679",
        "version b10679 (fixture)",
        "notice\nVersion: 1.2.3 (build 10679)",
    ] {
        assert_eq!(verify::parse(bytes.as_bytes()).unwrap(), "version: b10679");
    }
    for bytes in [
        "",
        "random 10679",
        "version 106790",
        "version: 10678 (10679)",
        "version: 10679x",
    ] {
        assert!(verify::parse(bytes.as_bytes()).is_err());
    }
}

#[path = "../../tests/model_local/build.rs"]
mod build;

fn simulated_release(dir: &Directory, bytes: &[u8]) -> Result<Installed> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer.start_file(server(), zip::write::SimpleFileOptions::default())?;
    writer.write_all(bytes)?;
    let (plan, file) = fixture(&writer.finish()?.into_inner(), "zip");
    publish::install(dir, &plan, vec![file], &progress(&plan), verify::executable)
}

#[tokio::test]
async fn verified_install_activation_respects_live_identity_and_restores_prior_runtime_on_failure(
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let base = Directory::open(&root.join("runtime/llamacpp"), true)?;
    let initial = build::simulator(&root.join("bin"));
    let bytes = fs::read(&initial)?;
    let model = root.join("models/user/local.gguf");
    fs::create_dir_all(model.parent().unwrap())?;
    fs::write(&model, b"fixture")?;
    let settings = json!({"mode":"local","local":{"model":model,"ctx_size":"auto","port":0,"backend":"cpu"},
        "action_surface":{"support_matrix":[{"profile":"trusted-local.v1","provider":"local","model":"*.gguf","adapter":"llama_cpp.chat_completions","status":"developer"}]}});
    let engine = crate::models::LocalEngine::new(&settings, &root, &root)?;
    let model = model.to_str().unwrap();
    let owner = engine
        .select_cancellable(
            model,
            "",
            None,
            None,
            Cancellation::default(),
            |_, _| Ok(()),
        )
        .await?;
    let original = owner.status().unwrap();
    let id = original["instance_id"].as_str().unwrap().to_owned();
    assert!(engine
        .install_runtime(
            simulated_release(&base, &bytes)?,
            "stale".into(),
            Cancellation::default(),
            |_| panic!()
        )
        .await
        .is_err());
    assert_eq!(owner.status().unwrap()["pid"], original["pid"]);
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(engine
        .install_runtime(
            simulated_release(&base, &bytes)?,
            id.clone(),
            cancel,
            |_| panic!()
        )
        .await
        .is_err());
    assert_eq!(owner.status().unwrap()["pid"], original["pid"]);
    let err = engine
        .install_runtime(
            simulated_release(&base, &bytes)?,
            id,
            Cancellation::default(),
            |_| anyhow::bail!("simulated settings failure"),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("simulated settings failure"),
        "{err}"
    );
    let restored = owner.status().unwrap();
    assert_ne!(restored["pid"], original["pid"]);
    assert_eq!(engine.configured_binary().unwrap(), initial);
    let installed = simulated_release(&base, &bytes)?;
    let binary = installed.binary().to_owned();
    let expected = binary.clone();
    engine
        .install_runtime(
            installed,
            restored["instance_id"].as_str().unwrap().to_owned(),
            Cancellation::default(),
            move |description| {
                assert_eq!(description["binary"], json!(expected));
                Ok(())
            },
        )
        .await?;
    assert_eq!(engine.configured_binary().unwrap(), binary);
    assert_ne!(owner.status().unwrap()["pid"], restored["pid"]);
    engine.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn repair_cache_keeps_prior_bytes_and_rechecks_the_selected_copy() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let (plan, mut archive) = zip("bin/lib");
    let asset = &plan.assets[0];
    archive.rewind()?;
    let mut good = Vec::new();
    archive.read_to_end(&mut good)?;
    let dir = Directory::open(&root, true)?;
    let prior = root.join(&asset.name);
    let repaired = root.join(format!(".verified-{}", asset.hash));
    fs::write(&prior, &good)?;
    let mut checked = fetch::obtain(&dir, asset, 0, &progress(&plan), true).await?;
    verify_bytes(&mut checked, &asset.hash, asset.size, &|| false)?;
    fs::write(&prior, b"retained")?;
    fs::write(&repaired, &good)?;
    let mut cached = fetch::obtain(&dir, asset, 0, &progress(&plan), false).await?;
    verify_bytes(&mut cached, &asset.hash, asset.size, &|| false)?;
    fs::write(&repaired, vec![0u8; good.len()])?;
    let mut damaged = fetch::obtain(&dir, asset, 0, &progress(&plan), false).await?;
    assert!(verify_bytes(&mut damaged, &asset.hash, asset.size, &|| false).is_err());
    assert_eq!(fs::read(prior)?, b"retained");
    Ok(())
}
