use super::{inspection, manifest::Contents, stage};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{env, ffi::OsString, io::Read, path::Path};
use variant1_runtime::artifacts::files::Directory;

const FORMAT: &str = "variant1.installation-verification.v1";

fn read_record(path: &Path, app: &Path) -> Result<Value> {
    let dir = Directory::open(path.parent().context("record directory")?, false)?;
    ensure!(
        !dir.path.canonicalize()?.starts_with(app),
        "record inside app"
    );
    let file = dir.read(path.file_name().context("record name")?)?;
    let mut bytes = Vec::new();
    file.take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "record too large");
    let record = variant1_kernel_supervisor::bridge::parse_payload(&bytes)?;
    ensure!(
        record["schema"] == stage::FORMAT
            && record["status"] == "staged"
            && record["desktop_verified"] == true,
        "invalid staging record"
    );
    for key in [
        "tree_sha256",
        "host_sha256",
        "desktop_sha256",
        "runtime_sha256",
        "worker_sha256",
    ] {
        ensure!(
            record[key].as_str().is_some_and(|hash| hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "invalid digest"
        );
    }
    Ok(record)
}

fn verify(app: &Path, record: &Path, step: &mut &'static str) -> Result<Value> {
    let app = Directory::open(app, false)?.path.canonicalize()?;
    *step = "record_unavailable";
    let expected = read_record(record, &app)?;
    *step = "installation_unavailable";
    let root = if cfg!(target_os = "macos") {
        app.join("Contents/Resources")
    } else {
        app.clone()
    };
    let host = root
        .join("bin")
        .join(format!("variant1-host{}", env::consts::EXE_SUFFIX));
    ensure!(
        inspection::executable(&host)? == expected["host_sha256"],
        "host mismatch"
    );
    let mut report = inspection::inspect_at(&host, expected["desktop_sha256"].as_str(), step)?;
    *step = "inventory_unverified";
    report["tree_sha256"] = Contents::installation_digest(&app)?.into();
    report["schema"] = stage::FORMAT.into();
    report["status"] = "staged".into();
    ensure!(report == expected, "staging record mismatch");
    report["schema"] = FORMAT.into();
    report["status"] = "ok".into();
    Ok(report)
}

pub(crate) fn command(args: &[OsString]) -> i32 {
    let [app, flag, record] = args else { return 2 };
    let (app, record) = (Path::new(app), Path::new(record));
    if flag != "--record" || !app.is_absolute() || !record.is_absolute() {
        return 2;
    }
    let mut step = "installation_unavailable";
    let result = verify(app, record, &mut step);
    let status = i32::from(result.is_err());
    let report =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":step}));
    println!("{report}");
    status
}
