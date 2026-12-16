use super::*;
use crate::models::LocalEngine;
use serde_json::json;

struct Paused {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    area: Directory,
    target: PathBuf,
    pending: PathBuf,
    record: Withdrawal,
}

fn pause(committed: bool) -> Result<Paused> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let store = Store(root.join("models"));
    let names = ["nested/test.gguf".to_owned(), "mmproj-test.gguf".to_owned()];
    let repo = "test/withdrawal";
    let revision = "d".repeat(40);
    let id = library::download_id(repo, &revision, &names);
    let source = json!({"repo":repo,"revision":revision,"paths":names,"projector":names[1]});
    let stage = store.begin(&id, 16)?;
    fs::create_dir(stage.path().join("nested"))?;
    for file in &names {
        fs::write(stage.path().join(file), b"GGUFdata")?;
    }
    store.publish(stage, &id, &source)?;
    let area = Directory::open(&store.0, false)?.child(".downloads", false)?;
    let target = store.targets(false)?.path.join(&id);
    let mut record = Withdrawal {
        version: 1,
        id: id.clone(),
        hold: format!("withdraw-{}", "c".repeat(32)),
        committed: false,
        files: snapshot(&target, &id, &source)?,
        source,
    };
    record.publish(&area)?;
    let pending = area.child(&record.hold, true)?.path.join(&id);
    rename(&target, &pending)?;
    if committed {
        record.committed = true;
        record.publish(&area)?;
    }
    Ok(Paused {
        _tmp: tmp,
        root,
        area,
        target,
        pending,
        record,
    })
}

#[test]
fn restore_uncommitted_removal_before_reading_the_saved_model() -> Result<()> {
    let test = pause(false)?;
    let other = test.area.path.join("withdraw-unrelated");
    fs::create_dir(&other)?;
    fs::write(other.join("user"), b"untouched")?;
    let model = test.target.join("nested/test.gguf");
    let settings = json!({"local":{"model":model},"action_surface":{"support_matrix":[{
        "profile":"trusted-local.v1","provider":"local","model":"*.gguf",
        "adapter":"llama_cpp.chat_completions","status":"developer"}]}});
    let engine = LocalEngine::new(&settings, &test.root, &test.root)?;
    assert_eq!(engine.installed()?.len(), 1);
    let expected = model.to_str().unwrap();
    assert_eq!(
        engine.current(),
        expected.strip_prefix(r"\\?\").unwrap_or(expected)
    );
    assert_eq!(
        std::path::Path::new(&engine.current()).canonicalize()?,
        model.canonicalize()?
    );
    assert!(!test.pending.exists() && !test.area.path.join(RECEIPT).exists());
    assert_eq!(fs::read(other.join("user"))?, b"untouched");
    Ok(())
}

#[test]
fn finish_committed_partial_cleanup_without_restoring_the_download() -> Result<()> {
    let test = pause(true)?;
    fs::remove_file(test.pending.join("nested/test.gguf"))?;
    fs::remove_file(test.pending.join(MANIFEST))?;
    let engine = LocalEngine::unavailable(&test.root)?;
    assert!(engine.installed()?.is_empty());
    assert!(!test.pending.exists() && !test.area.path.join(RECEIPT).exists());
    assert!(!test.target.exists());
    Ok(())
}

#[test]
fn unexpected_entries_replacement_and_a_corrupt_record_preserve_evidence() -> Result<()> {
    for changed in ["extra", "replace", "record", "target"] {
        let test = pause(true)?;
        let existing = test.pending.join("nested/test.gguf");
        let record = test.area.path.join(RECEIPT);
        match changed {
            "extra" => fs::write(test.pending.join("extra"), b"user")?,
            "replace" => {
                fs::rename(&existing, test.root.join("before"))?;
                fs::write(&existing, b"GGUFuser")?;
            }
            "record" => {
                let mut value = serde_json::to_value(&test.record)?;
                value["hold"] = "../outside".into();
                fs::write(&record, serde_json::to_vec(&value)?)?;
            }
            _ => fs::create_dir(&test.target)?,
        }
        let engine = LocalEngine::unavailable(&test.root)?;
        assert!(engine.library_snapshot()?["warning"]
            .as_str()
            .unwrap()
            .contains("needs review"));
        assert!(record.is_file() && existing.is_file());
        assert_eq!(
            fs::read(test.pending.join("mmproj-test.gguf"))?,
            b"GGUFdata"
        );
    }
    Ok(())
}
