mod build;
mod worker;

use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode},
};

const USAGE: &str = "cargo native [--check] [--release] [--profile-dir /absolute/directory]
cargo native --check-profile /absolute/profile [--verify-copy /absolute/copy] [--verify-model-key KEY]
cargo native --copy-profile /absolute/profile /absolute/new-copy
Build both native components offline and start the source desktop.
--check verifies the source worker and both builds without opening a window or profile.
--check-profile builds only the host and inspects a stopped profile. KEY is a private key file path or current-user on Windows.
--copy-profile creates a separate, verified copy of a stopped profile, including private settings. The destination must be new.";

#[derive(Default, Debug)]
struct Args {
    check: bool,
    release: bool,
    data: Option<PathBuf>,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>, profile: Option<OsString>) -> Result<Self> {
        let mut result = Self::default();
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            match flag.to_str() {
                Some("--check") if !result.check => result.check = true,
                Some("--release") if !result.release => result.release = true,
                Some("--profile-dir") if result.data.is_none() => {
                    result.data = Some(args.next().context(USAGE)?.into())
                }
                _ => bail!(USAGE),
            }
        }
        if result.data.is_none() {
            result.data = profile.map(PathBuf::from);
        }
        Ok(result)
    }
}

fn check_profile(root: &Path, path: &Path) -> Result<()> {
    const BAD: &str = "Use an absolute native profile directory outside the checkout.";
    ensure!(
        path.is_absolute() && !path.components().any(|p| matches!(p, Component::ParentDir)),
        BAD
    );
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                ensure!(meta.is_dir(), BAD);
                let real = ancestor.canonicalize().context(BAD)?;
                ensure!(
                    !real.starts_with(root) && (path != ancestor || !root.starts_with(&real)),
                    BAD
                );
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => bail!(BAD),
        }
    }
    bail!(BAD)
}

fn desktop(root: &Path, ui: &Path, host: &Path, args: &Args) -> Command {
    let mut app = Command::new(ui);
    app.current_dir(root)
        .env("VARIANT1_RUST_HOST", host)
        .env("VARIANT1_RUST_HOST_MODE", "native")
        .env_remove("VARIANT1_NATIVE_SMOKE")
        .env_remove("VARIANT1_RUST_PACKAGED");
    if let Some(dir) = &args.data {
        app.env("VARIANT1_NATIVE_DATA_DIR", dir);
    }
    app
}

fn validate_inspection(root: &Path, args: &[OsString]) -> Result<()> {
    let [profile, flags @ ..] = args else {
        bail!(USAGE)
    };
    check_profile(root, Path::new(profile))?;
    let (mut copy, mut key) = (false, false);
    for pair in flags.chunks(2) {
        let [flag, value] = pair else { bail!(USAGE) };
        if flag == "--verify-copy" && !copy {
            check_profile(root, Path::new(value))?;
            copy = true;
        } else if flag == "--verify-model-key" && !key {
            #[cfg(unix)]
            ensure!(Path::new(value).is_absolute(), USAGE);
            #[cfg(windows)]
            ensure!(value == "current-user", USAGE);
            key = true;
        } else {
            bail!(USAGE);
        }
    }
    Ok(())
}

fn validate_copy(root: &Path, args: &[OsString]) -> Result<()> {
    let [source, destination] = args else {
        bail!(USAGE)
    };
    check_profile(root, Path::new(source))?;
    let copy = Path::new(destination);
    check_profile(root, copy)?;
    ensure!(
        matches!(copy.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "Choose a new profile directory that does not already exist."
    );
    Ok(())
}

#[cfg(unix)]
fn start(mut app: Command) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    Err(app.exec()).context("Could not launch the native executable")
}

#[cfg(windows)]
fn start(mut app: Command) -> Result<ExitCode> {
    let result = app
        .status()
        .context("Could not launch the native executable")?;
    Ok(result
        .code()
        .and_then(|v| u8::try_from(v).ok())
        .map(ExitCode::from)
        .unwrap_or(ExitCode::FAILURE))
}

fn main() -> Result<ExitCode> {
    let argv: Vec<_> = env::args_os().skip(1).collect();
    if argv.len() == 1 && (argv[0] == "--help" || argv[0] == "-h") {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .context("Cannot locate checkout")?;
    if argv
        .first()
        .is_some_and(|flag| flag == "--check-profile" || flag == "--copy-profile")
    {
        if argv[0] == "--check-profile" {
            validate_inspection(&root, &argv[1..])?;
        } else {
            validate_copy(&root, &argv[1..])?;
        }
        let host = build::component(&root, "host", "variant1-host", false)?;
        let mut inspect = Command::new(host);
        inspect.args(argv);
        return start(inspect);
    }
    let args = Args::parse(argv, env::var_os("VARIANT1_NATIVE_DATA_DIR"))?;
    if let Some(path) = &args.data {
        check_profile(&root, path)?;
    }
    worker::check(&root)?;
    let host = build::component(&root, "host", "variant1-host", args.release)?;
    let ui = build::component(&root, "desktop", "variant1-desktop", args.release)?;
    if args.check {
        println!("Native source check passed. Rust desktop and host built, CPython worker imports and dependency versions verified.");
        return Ok(ExitCode::SUCCESS);
    }
    start(desktop(&root, &ui, &host, &args))
}

#[cfg(test)]
mod tests;
