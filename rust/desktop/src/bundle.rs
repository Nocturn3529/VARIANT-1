use std::{
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    process::Command,
};

fn directory(path: &Path) -> Result<(), String> {
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "Missing or invalid application directory {}",
            path.display()
        ));
    }
    Ok(())
}

fn file(path: &Path, executable: bool) -> Result<(), String> {
    let valid = fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            return m.is_file() && m.permissions().mode() & 0o111 != 0;
        }
        #[cfg(not(unix))]
        let _ = executable;
        m.is_file()
    });
    if !valid {
        return Err(format!(
            "Missing or invalid application file {}",
            path.display()
        ));
    }
    Ok(())
}

fn check_profile(data: &Path, installation: &Path) -> Result<(), String> {
    let installation = installation
        .canonicalize()
        .map_err(|_| "Cannot resolve the installation")?;
    if data.is_absolute() && !data.components().any(|c| c == Component::ParentDir) {
        for parent in data.ancestors() {
            match parent.canonicalize() {
                Ok(dir)
                    if dir.is_dir()
                        && !dir.starts_with(&installation)
                        && (parent != data || !installation.starts_with(&dir)) =>
                {
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                _ => break,
            }
        }
    }
    Err("Choose a native profile outside the application directory".into())
}

pub(super) fn resolve(
    desktop: &Path,
    data: &Path,
    mac: bool,
    suffix: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let location = desktop
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or("Cannot locate the native application directory")?;
    directory(location)?;
    let root = if mac {
        let contents = location
            .parent()
            .filter(|_| location.ends_with("Contents/MacOS"))
            .ok_or("Place the native executable inside Contents/MacOS")?;
        directory(contents)?;
        check_profile(
            data,
            contents.parent().ok_or("Missing macOS app directory")?,
        )?;
        contents.join("Resources")
    } else {
        check_profile(data, location)?;
        location.to_owned()
    };
    let bin = root.join("bin");
    let host = bin.join(format!("variant1-host{suffix}"));
    directory(&root)?;
    directory(&root.join("config"))?;
    file(&root.join("package.json"), false)?;
    directory(&bin)?;
    directory(&bin.join("_internal"))?;
    file(&bin.join(format!("variant1-worker{suffix}")), true)?;
    file(&host, true)?;
    Ok((root, host))
}

pub(super) fn configure(command: &mut Command, vars: impl Iterator<Item = (OsString, OsString)>) {
    let mut disable_driver = false;
    for (name, value) in vars {
        let upper = name.to_ascii_uppercase();
        if upper == "VARIANT1_CUA_DRIVER"
            && matches!(
                value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
                "0" | "disabled" | "false" | "off"
            )
        {
            disable_driver = true;
        }
        if upper.as_encoded_bytes().starts_with(b"VARIANT1_") && upper != "VARIANT1_SECRETSTORE_KEY"
        {
            command.env_remove(name);
        }
    }
    if disable_driver {
        command.env("VARIANT1_CUA_DRIVER", "disabled");
    }
    command
        .env("VARIANT1_RUST_HOST_MODE", "native")
        .env("VARIANT1_RUST_PACKAGED", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH")
        .env_remove("VIRTUAL_ENV");
}

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
