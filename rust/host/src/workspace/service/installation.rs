use super::{jobs, records, store, WorkService};
use anyhow::{ensure, Result};
use serde_json::{json, Value};

impl WorkService {
    pub const RUNTIME_INSTALL: &'static str = "inference.runtime.install.native.v1";
    pub const PYTHON_INSTALL: &'static str = "inference.runtime.install.v1";
    pub const INSTALL_TARGET: &'static str = "managed-binary:llamacpp";

    pub fn enqueue_install(&self, request_id: &str, manifest: &Value) -> Result<Value> {
        let request = store::clean(request_id, 200, true)?;
        ensure!(
            manifest["target_id"] == Self::INSTALL_TARGET && manifest["runtime_id"] == "llamacpp",
            "invalid installation target"
        );
        self.write(|db|{
            ensure!(!self.0.dispatch.stopping(),"work service stopping");
            let mut manifest=manifest.clone();
            let target=Self::INSTALL_TARGET;
            let mut prior=db.prepare_cached("SELECT * FROM work_job WHERE owner_kind='inference_runtime' AND owner_id=? AND kind IN (?,?) AND idempotency_key=? LIMIT 2")?;
            let mut rows=prior.query([target,Self::RUNTIME_INSTALL,Self::PYTHON_INSTALL,request])?;
            if let Some(job)=rows.next()?.map(records::job).transpose()?{
                ensure!(job["kind"]==Self::RUNTIME_INSTALL && rows.next()?.is_none(),"conflicting runtime installation");
                manifest["binding"]=job["input_manifest"]["binding"].clone();
            }else{
                let mut active=db.prepare_cached("SELECT * FROM work_job WHERE kind IN (?,?) AND status IN ('queued','leased','running','waiting')")?;
                let mut pending=active.query([Self::RUNTIME_INSTALL,Self::PYTHON_INSTALL])?;
                while let Some(row)=pending.next()?{
                    let existing=records::job(row)?;
                    ensure!(existing["owner"]["id"]!=target && existing["input_manifest"]["target_id"]!=target,"installation pending");
                }
            }
            jobs::enqueue(db,&json!({"kind":Self::RUNTIME_INSTALL,"owner_kind":"inference_runtime","owner_id":target,"scope":{},
                "idempotency_key":request,"max_attempts":1,"input_manifest":manifest}))
        })
    }

    pub fn installation(&self, id: &str) -> Result<Value> {
        self.access(|db| Self::installation_record(db, id))
    }

    fn installation_record(db: &rusqlite::Connection, id: &str) -> Result<Value> {
        let job = store::job(db, store::clean(id, 200, true)?)?;
        ensure!(
            (job["kind"] == Self::RUNTIME_INSTALL || job["kind"] == Self::PYTHON_INSTALL)
                && job["scope"] == records::normalized_scope(&json!({}))?
                && job["owner"]["kind"] == "inference_runtime"
                && job["owner"]["id"] == Self::INSTALL_TARGET
                && job["input_manifest"]["runtime_id"] == "llamacpp"
                && job["input_manifest"]["target_id"] == Self::INSTALL_TARGET,
            "invalid installation owner"
        );
        Ok(job)
    }

    pub fn cancel_install(&self, id: &str) -> Result<bool> {
        self.write(|db| {
            let job = Self::installation_record(db, id)?;
            if !matches!(
                job["status"].as_str(),
                Some("queued" | "leased" | "running" | "waiting")
            ) {
                return Ok(false);
            }
            Ok(jobs::cancel(db, "", id, "cancelled by user", &job["revision"])?.is_some())
        })
    }
}
