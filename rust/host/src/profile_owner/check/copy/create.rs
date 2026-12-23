use super::super::{present, Check, Directory};
use super::{scan, verify, Inventory, Reader, Scope, Stamp};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::ffi::OsString;
#[cfg(unix)]
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use variant1_runtime::artifacts::files::Stage;
use variant1_workbench_files::profile::validate_copy_destination;
use zeroize::Zeroizing;

const FORMAT: &str = "variant1.profile-copy.v1";

fn write_tree(source_reader: &Reader<'_>, staging: &Path, files: &Inventory) -> Result<()> {
    let mut buffer = Zeroizing::new(vec![0u8; 128 * 1024]);
    for (relative, stamp) in files {
        if relative.as_os_str().is_empty() {
            continue;
        }
        let parent = staging.join(relative.parent().context("missing parent")?);
        let dir = Directory::open(&parent, false)?;
        let name = relative.file_name().context("missing entry")?;
        ensure!(!present(&parent.join(name))?, "destination collision");
        if stamp.directory {
            dir.child(name, true)?;
            continue;
        }
        let mut source = source_reader.open(relative, stamp)?;
        let mut output = Stage::new(&dir)?;
        let mut remaining = stamp.size;
        while remaining != 0 {
            let n = remaining.min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..n])?;
            output.writer().write_all(&buffer[..n])?;
            remaining -= n as u64;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        variant1_workbench_files::copy_metadata(&source, output.writer())?;
        ensure!(Stamp::from_file(&source)? == *stamp, "source changed");
        output.publish(&dir, name, false)?;
    }
    #[cfg(unix)]
    for (name, entry) in files.iter().rev() {
        if entry.directory {
            File::open(staging.join(name))?.sync_all()?;
        }
    }
    Ok(())
}

fn create(check: &mut Check, profile: &Path, destination: &Path) -> Result<Value> {
    let mut report = check.run(profile, None)?;
    check.step = "connection_record_present";
    ensure!(
        !check.warnings.contains(&check.step),
        "profile may still be active"
    );
    check.step = "copy_destination_unavailable";
    let source = Directory::open(profile, false)?.path.canonicalize()?;
    let parent = Directory::open(destination.parent().context("no parent")?, false)?
        .path
        .canonicalize()?;
    let target = parent.join(destination.file_name().context("no file name")?);
    ensure!(
        !parent.starts_with(&source) && !present(&target)?,
        "unsafe destination"
    );
    validate_copy_destination(&target).map_err(anyhow::Error::msg)?;
    check.step = "copy_source_unavailable";
    let first = scan(&source, check.scope)?;
    check.step = "copy_staging_failed";
    let mut builder = tempfile::Builder::new();
    builder.prefix(".variant1-profile-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(&parent)?;
    write_tree(&Reader::new(&source, check)?, staging.path(), &first)?;
    check.step = "copy_unverified";
    let mut other = Check::default();
    other.run(staging.path(), None)?;
    report["verified_copy"] = verify(&source, staging.path(), check, &other)?;
    other.recheck()?;
    drop(other);
    check.step = "profile_changed";
    check.recheck()?;
    ensure!(scan(&source, check.scope)? == first, "source changed");
    check.step = "copy_destination_unavailable";
    validate_copy_destination(&target).map_err(anyhow::Error::msg)?;
    check.step = "copy_publish_failed";
    variant1_workbench_files::rename(staging.path(), &target)?;
    let _ = staging.keep();
    #[cfg(unix)]
    {
        check.step = "copy_durability_unconfirmed";
        File::open(parent)?.sync_all()?;
    }
    report["schema"] = FORMAT.into();
    report["created"] = true.into();
    Ok(report)
}

pub(in crate::profile_owner) fn command(args: &[OsString], scope: Scope) -> i32 {
    let [source, destination] = args else {
        return 2;
    };
    let (source, destination) = (Path::new(source), Path::new(destination));
    if !source.is_absolute() || !destination.is_absolute() {
        return 2;
    }
    let mut check = Check {
        scope,
        ..Check::default()
    };
    let result = create(&mut check, source, destination);
    let code = i32::from(result.is_err());
    let report =
        result.unwrap_or_else(|_| json!({"schema":FORMAT,"status":"blocked","reason":check.step}));
    println!("{report}");
    code
}
