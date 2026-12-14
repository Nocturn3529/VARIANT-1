use super::{catalog, ensure, json, library, storage, Context, LocalEngine, Path, Result, Value};

const CHANGED: &str = "This download is no longer eligible for removal.";

fn source_id(row: &Value) -> Result<String> {
    let source = &row["source"];
    let repo = source["repo"].as_str().context(CHANGED)?;
    catalog::repo_id(repo)?;
    let rev = source["revision"].as_str().context(CHANGED)?;
    ensure!(
        rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
        CHANGED
    );
    let files = catalog::selection(&source["paths"])?;
    ensure!(
        files.len() == source["paths"].as_array().context(CHANGED)?.len(),
        CHANGED
    );
    let original: Vec<String> = serde_json::from_value(source["paths"].clone())?;
    Ok(library::download_id(repo, rev, &original))
}

impl LocalEngine {
    fn unselected(&self, directory: &Path, settings: &Value) -> Result<()> {
        let beneath = |path: &str| {
            if path.is_empty() {
                return false;
            }
            let resolved = self.0.library.resolve(path);
            let path = Path::new(resolved.as_deref().unwrap_or(path));
            path.starts_with(directory)
                || path.canonicalize().is_ok_and(|p| p.starts_with(directory))
        };
        for field in ["model", "mmproj"] {
            if let Some(raw) = settings.get(field) {
                ensure!(!beneath(raw.as_str().context(CHANGED)?.trim()), CHANGED);
            }
        }
        let state = self.state();
        ensure!(
            state.switching.is_none()
                && !beneath(&state.selected.path)
                && !beneath(&state.selected.projector),
            CHANGED
        );
        Ok(())
    }

    pub fn removal_preview(&self, row: &Value, settings: &Value) -> Result<Value> {
        ensure!(
            row["managed_download"] == true
                && row["active"] == false
                && row["file_identity"].is_string(),
            CHANGED
        );
        let id = source_id(row)?;
        let directory = self.0.library.root.join("huggingface").join(&id);
        let model = Path::new(row["path"].as_str().context(CHANGED)?);
        ensure!(model.starts_with(&directory), CHANGED);
        self.unselected(&directory, settings)?;
        let mut files = Vec::new();
        let mut receipts = json!({});
        let mut metadata = None;
        let mut total = 0u64;
        let source = &row["source"];
        let projector = source["projector"].as_str().context(CHANGED)?;
        let projector = library::split(projector).map_or(projector, |split| split.0);
        for (path, stamp) in storage::verify(&directory, &id, source)? {
            let path = path
                .to_str()
                .context(CHANGED)?
                .replace(std::path::MAIN_SEPARATOR, "/");
            receipts[&path] = stamp.receipt(&path)?.into();
            if path == storage::MANIFEST {
                metadata = Some(stamp.bytes());
                continue;
            }
            let group = library::split(&path).map_or(path.as_str(), |split| split.0);
            let is_projector = !projector.is_empty() && group == projector;
            total = total.checked_add(stamp.bytes()).context(CHANGED)?;
            files.push(
                json!({"path":path,"bytes":stamp.bytes(),"sha256":"","projector":is_projector}),
            );
        }
        files.sort_unstable_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        Ok(json!({
            "action":{"operation":"delete","model_id":row["id"],"file_identity":row["file_identity"],"source":source},
            "manifest":{"files":files,"total_bytes":total,"metadata_file":storage::MANIFEST,
                "metadata_bytes":metadata.context(CHANGED)?},
            "receipts":receipts
        }))
    }

    pub fn verify_removal(&self, preview: &Value, settings: &Value) -> Result<String> {
        let id = &preview["action"]["model_id"];
        let row = self
            .inventory(true)?
            .into_iter()
            .find(|row| row["id"] == *id)
            .context(CHANGED)?;
        ensure!(self.removal_preview(&row, settings)? == *preview, CHANGED);
        source_id(&row)
    }

    pub async fn remove_reviewed(
        &self,
        preview: Value,
        current: impl Fn() -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let permit = self.0.slot.clone().try_acquire_owned()?;
        let owner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _lifecycle = owner.0.lifecycle.blocking_lock();
            let downloads = &owner.0.downloads;
            let mut history = downloads.history()?;
            ensure!(
                !history.read_only && !downloads.shutdown.is_cancelled(),
                CHANGED
            );
            let settings = current()?;
            let id = owner.verify_removal(&preview, &settings)?;
            ensure!(
                !history
                    .jobs
                    .iter()
                    .any(|job| job["target"] == id && job["status"] == "running"),
                CHANGED
            );
            let action = &preview["action"];
            downloads.store.remove_reviewed(
                &id,
                &action["source"],
                &preview["receipts"],
                || {
                    ensure!(!downloads.shutdown.is_cancelled(), CHANGED);
                    ensure!(current()? == settings, CHANGED);
                    Ok(())
                },
            )?;
            if history.save(&downloads.store).is_err() {
                history.warning = "Model removed. Download history could not be saved.";
            }
            Ok(json!({"deleted":action["model_id"]}))
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn changed_settings_after_withdrawal_restore_the_original_download() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let engine = LocalEngine::unavailable(tmp.path())?;
        let store = &engine.0.downloads.store;
        let names = vec!["model.gguf".to_owned()];
        let rev = "1".repeat(40);
        let id = library::download_id("example/fixture", &rev, &names);
        let stage = store.begin(&id, 8)?;
        std::fs::write(stage.path().join(&names[0]), b"GGUFdata")?;
        let source = json!({"repo":"example/fixture","revision":rev,"paths":names,"projector":""});
        store.publish(stage, &id, &source)?;
        let row = engine.library_snapshot()?["installed"][0].clone();
        let proof = engine.removal_preview(&row, &json!({}))?;
        let target = row["path"].as_str().unwrap().to_owned();
        let selected = target.clone();
        let n = AtomicUsize::new(0);
        assert!(engine
            .remove_reviewed(proof.clone(), move || {
                if n.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Ok(json!({}));
                }
                assert!(!Path::new(&selected).exists());
                Ok(json!({"model":selected}))
            })
            .await
            .is_err());
        assert_eq!(std::fs::read(&target)?, b"GGUFdata");
        assert_eq!(
            engine.removal_preview(&engine.library_snapshot()?["installed"][0], &json!({}))?,
            proof
        );
        assert!(!store.pending_withdrawal());
        let mut wrong = proof["receipts"].clone();
        wrong["model.gguf"] = "different".into();
        assert!(store
            .remove_reviewed(&id, &source, &wrong, || panic!("unapproved deletion"))
            .is_err());
        assert_eq!(std::fs::read(target)?, b"GGUFdata");
        Ok(())
    }
}
