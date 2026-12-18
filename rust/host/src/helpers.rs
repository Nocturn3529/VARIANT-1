use std::{ffi::OsString, io::ErrorKind, path::Path};

#[cfg(target_os = "linux")]
fn metadata(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    variant1_workbench_files::copy_metadata(&options.open(source)?, &options.open(target)?)
}

fn workbench(args: &[OsString]) -> i32 {
    let [operation, source, target] = args else {
        return 2;
    };
    let (from, to) = (Path::new(source), Path::new(target));
    if !from.is_absolute() || !to.is_absolute() {
        return 2;
    }
    let result = match operation.to_str() {
        Some("rename") => variant1_workbench_files::rename(from, to),
        #[cfg(target_os = "linux")]
        Some("metadata") => metadata(from, to),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            if e.kind() == ErrorKind::AlreadyExists {
                eprintln!("destination_exists");
            } else {
                eprintln!("{e}");
            }
            1
        }
    }
}

fn cleanup(args: &[OsString]) -> i32 {
    let [profile] = args else {
        return 2;
    };
    let profile = Path::new(profile);
    if !profile.is_absolute() {
        return 2;
    }
    let installed = match std::env::var_os("VARIANT1_RUST_PACKAGED").as_deref() {
        None => false,
        Some(v) if v == "0" => false,
        Some(v) if v == "1" => true,
        _ => return 2,
    };
    i32::from(
        variant1_runtime::web_search::managed::cleanup_after_exit(profile, installed).is_err(),
    )
}

pub(super) fn helper(args: &[OsString]) -> Option<i32> {
    use crate::profile_owner::{copy_profile, inspect, Scope};
    match args.first()?.to_str()? {
        "--check-installation" => Some(crate::bundle::inspection::command(&args[1..])),
        "--verify-installation" => Some(crate::bundle::record::command(&args[1..])),
        "--stage-installation" => Some(crate::bundle::stage::command(&args[1..])),
        "--check-profile" => Some(inspect(&args[1..], Scope::Profile)),
        "--copy-profile" => Some(copy_profile(&args[1..], Scope::Profile)),
        "--check-electron-profile" => Some(inspect(&args[1..], Scope::Electron)),
        "--copy-electron-profile" => Some(copy_profile(&args[1..], Scope::Electron)),
        "--check-development-profile" => Some(inspect(&args[1..], Scope::Development)),
        "--copy-development-profile" => Some(copy_profile(&args[1..], Scope::Development)),
        "--workbench-file" => Some(workbench(&args[1..])),
        "--cleanup-searxng" => Some(cleanup(&args[1..])),
        _ => None,
    }
}
