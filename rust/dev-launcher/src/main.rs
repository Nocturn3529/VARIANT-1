#[cfg(target_os = "macos")]
mod archive;
mod build;
mod worker;

use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode},
};

const USAGE: &str = "cargo native [--check] [--release] [--profile-dir /absolute/directory | --trial-profile /absolute/copy]
cargo native --compare-profiles [--release]
cargo native --check-profile /absolute/profile [--verify-upgrade] [--verify-artifacts] [--verify-copy /absolute/copy | --verify-history /absolute/trial] [--verify-model-key KEY]
cargo native --copy-profile /absolute/profile /absolute/new-copy
cargo native --check-electron-profile /absolute/userData [--verify-upgrade] [--verify-artifacts] [--verify-copy /absolute/copy | --verify-history /absolute/trial] [--verify-model-key KEY]
cargo native --copy-electron-profile /absolute/userData /absolute/new-copy
cargo native --check-development-profile [--verify-upgrade] [--verify-artifacts] [--verify-copy /absolute/copy | --verify-history /absolute/trial] [--verify-model-key KEY]
cargo native --copy-development-profile /absolute/new-copy
cargo native --stage /absolute/new-application --worker /absolute/variant1-worker [--managed-browser] [--desktop-driver]
cargo native --archive-macos /absolute/new-folder --worker /absolute/variant1-worker [--managed-browser] [--desktop-driver]
cargo native --verify-installation /absolute/application --record /absolute/staging-report.json
Build both native components offline and start the source desktop.
--check imports the pinned data packages, verifies the source worker and checks both builds without opening a window or profile.
--compare-profiles opens the offline comparison window without starting a service.
--trial-profile opens an existing profile with scheduled and queued work paused for this launch.
--check-profile builds only the host and inspects a stopped profile. KEY is a private key file path or current-user on Windows.
--verify-upgrade tests the native schema migrations on temporary SQLite copies.
--verify-artifacts hashes indexed saved files and checks their access records with --verify-history.
--verify-history compares saved conversations after a trial and allows new turns.
--copy-profile creates a separate, verified copy of a stopped profile, including private settings. Choose a new folder separate from the regular app profiles.
--check-development-profile and --copy-development-profile use this checkout's Electron development data.
--check-electron-profile and --copy-electron-profile use only application directories from a stopped Electron installation.
--stage builds a private release bundle using an existing frozen worker. Use a new .app path on macOS.
--archive-macos stages a private app and checks its ZIP after extraction on macOS.
--verify-installation compares a stopped bundle with a trusted staging report without running the bundle.
--managed-browser includes the pinned Playwright and Chromium files already installed in this checkout.
--desktop-driver includes the pinned driver from bin/cua-driver without running it.";

#[derive(Default, Debug)]
struct Args {
    check: bool,
    compare: bool,
    release: bool,
    trial: bool,
    data: Option<PathBuf>,
}

impl Args {
    fn check_mode(&self, mode: Option<&OsStr>) -> Result<()> {
        match mode.unwrap_or_default().to_str() {
            Some("" | "native") => Ok(()),
            Some("native-trial") if self.trial => Ok(()),
            _ => bail!("Unset VARIANT1_RUST_HOST_MODE. Only the native host is supported. Use --trial-profile for a trial copy."),
        }
    }

    fn parse(args: impl IntoIterator<Item = OsString>, profile: Option<OsString>) -> Result<Self> {
        let mut result = Self::default();
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            match flag.to_str() {
                Some("--electron" | "--adapter" | "--python" | "--legacy") => {
                    bail!("Electron and the Python service have been retired. Run cargo native without a service selector.")
                }
                Some("--compare-profiles") if !result.compare => result.compare = true,
                Some("--check") if !result.check => result.check = true,
                Some("--release") if !result.release => result.release = true,
                Some("--profile-dir" | "--trial-profile") if result.data.is_none() => {
                    result.trial = flag == "--trial-profile";
                    result.data = Some(args.next().context(USAGE)?.into())
                }
                _ => bail!(USAGE),
            }
        }
        if result.compare {
            ensure!(!result.check && result.data.is_none(), USAGE);
        } else if result.data.is_none() {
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
        .env(
            "VARIANT1_RUST_HOST_MODE",
            if args.trial { "native-trial" } else { "native" },
        )
        .env_remove("VARIANT1_NATIVE_SMOKE")
        .env_remove("VARIANT1_RUST_PACKAGED");
    if args.compare {
        app.arg("--compare-profiles")
            .env_remove("VARIANT1_NATIVE_DATA_DIR");
    }
    if let Some(dir) = &args.data {
        app.env("VARIANT1_NATIVE_DATA_DIR", dir);
    }
    if args.trial {
        variant1_workbench_files::profile::isolate_trial(&mut app);
    }
    app
}

fn validate_inspection(root: &Path, args: &[OsString]) -> Result<()> {
    let [profile, flags @ ..] = args else {
        bail!(USAGE)
    };
    check_profile(root, Path::new(profile))?;
    validate_checks(root, flags)
}

fn validate_checks(root: &Path, flags: &[OsString]) -> Result<()> {
    let (mut copy, mut key, mut upgrade, mut artifacts) = (false, false, false, false);
    let mut options = flags.iter();
    while let Some(flag) = options.next() {
        if flag == "--verify-artifacts" {
            ensure!(!artifacts, USAGE);
            artifacts = true;
            continue;
        }
        if flag == "--verify-upgrade" {
            ensure!(!upgrade, USAGE);
            upgrade = true;
            continue;
        }
        let Some(value) = options.next() else {
            bail!(USAGE)
        };
        if (flag == "--verify-copy" || flag == "--verify-history") && !copy {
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

fn validate_installation(args: &[OsString]) -> Result<()> {
    let [app, flag, report] = args else {
        bail!(USAGE)
    };
    ensure!(
        flag == "--record" && Path::new(app).is_absolute() && Path::new(report).is_absolute(),
        USAGE
    );
    Ok(())
}

fn validate_copy(root: &Path, args: &[OsString]) -> Result<()> {
    let [source, destination] = args else {
        bail!(USAGE)
    };
    check_profile(root, Path::new(source))?;
    validate_destination(root, destination)
}

fn validate_destination(root: &Path, destination: &OsStr) -> Result<()> {
    let copy = Path::new(destination);
    check_profile(root, copy)?;
    ensure!(
        matches!(copy.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "Choose a new profile directory that does not already exist."
    );
    variant1_workbench_files::profile::validate_copy_destination(copy).map_err(anyhow::Error::msg)
}

fn inspection_args(root: &Path, argv: &[OsString]) -> Result<Option<Vec<OsString>>> {
    let Some((mode, args)) = argv.split_first() else {
        return Ok(None);
    };
    let mut command = vec![mode.clone()];
    match mode.to_str() {
        Some("--check-profile" | "--check-electron-profile") => validate_inspection(root, args)?,
        Some("--copy-profile" | "--copy-electron-profile") => validate_copy(root, args)?,
        Some("--verify-installation") => validate_installation(args)?,
        Some("--check-development-profile") => {
            validate_checks(root, args)?;
            command.push(root.into());
        }
        Some("--copy-development-profile") => {
            let [destination] = args else { bail!(USAGE) };
            validate_destination(root, destination)?;
            command.push(root.into());
        }
        _ => return Ok(None),
    }
    command.extend_from_slice(args);
    Ok(Some(command))
}

#[derive(Default, Debug, PartialEq)]
struct Components {
    browser: bool,
    driver: bool,
}

fn staging_args(args: &[OsString]) -> Result<(&Path, &Path, Components)> {
    let [out, flag, worker, extra @ ..] = args else {
        bail!(USAGE)
    };
    let mut components = Components::default();
    for option in extra {
        if option == "--managed-browser" && !components.browser {
            components.browser = true;
        } else if option == "--desktop-driver" && !components.driver {
            components.driver = true;
        } else {
            bail!(USAGE)
        }
    }
    let (output, worker) = (Path::new(out), Path::new(worker));
    ensure!(
        flag == "--worker"
            && output.is_absolute()
            && worker.is_absolute()
            && (!cfg!(target_os = "macos") || output.extension().is_some_and(|s| s == "app"))
            && [output, worker]
                .iter()
                .all(|p| !p.components().any(|c| c == Component::ParentDir))
            && output.parent().is_some_and(Path::is_dir)
            && matches!(output.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
        "Choose a new absolute application path in an existing directory. Use .app on macOS."
    );
    let directory = worker.parent().context(USAGE)?;
    ensure!(
        worker.symlink_metadata()?.is_file()
            && directory
                .join("variant1-worker.json")
                .symlink_metadata()?
                .is_file()
            && directory.join("_internal").symlink_metadata()?.is_dir(),
        "Provide the frozen worker with its manifest and _internal directory."
    );
    Ok((output, worker, components))
}

fn stage(root: &Path, args: &[OsString]) -> Result<ExitCode> {
    let (out, worker, components) = staging_args(args)?;
    start(stage_command(root, out, worker, components)?)
}

fn stage_command(
    root: &Path,
    out: &Path,
    worker: &Path,
    components: Components,
) -> Result<Command> {
    let host = build::component(root, "host", "variant1-host", true)?;
    let desktop = build::bundled_desktop(root)?;
    let mut stage = Command::new(host);
    stage
        .arg("--stage-installation")
        .arg("--desktop")
        .arg(desktop)
        .arg("--worker")
        .arg(worker)
        .arg("--out")
        .arg(out);
    if components.browser {
        stage.arg("--managed-browser-from").arg(root);
    }
    if components.driver {
        stage
            .arg("--desktop-driver-from")
            .arg(root.join("bin/cua-driver"));
    }
    Ok(stage)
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
    if argv.first().is_some_and(|flag| flag == "--stage") {
        return stage(&root, &argv[1..]);
    }
    #[cfg(target_os = "macos")]
    if argv.first().is_some_and(|flag| flag == "--archive-macos") {
        return archive::run(&root, &argv[1..]);
    }
    if let Some(command) = inspection_args(&root, &argv)? {
        let host = build::component(&root, "host", "variant1-host", false)?;
        let mut inspect = Command::new(host);
        inspect.args(command);
        return start(inspect);
    }
    let args = Args::parse(argv, env::var_os("VARIANT1_NATIVE_DATA_DIR"))?;
    args.check_mode(env::var_os("VARIANT1_RUST_HOST_MODE").as_deref())?;
    if let Some(path) = &args.data {
        check_profile(&root, path)?;
        if args.trial {
            variant1_workbench_files::profile::validate_trial(path, Some(&root))
                .map_err(anyhow::Error::msg)?;
        }
    }
    if !args.compare {
        worker::check(&root, args.check)?;
    }
    let host = build::component(&root, "host", "variant1-host", args.release)?;
    let ui = build::component(&root, "desktop", "variant1-desktop", args.release)?;
    if args.check {
        println!(
            "Native source check passed. Rust desktop and host built, CPython worker and pinned data package imports verified."
        );
        return Ok(ExitCode::SUCCESS);
    }
    start(desktop(&root, &ui, &host, &args))
}

#[cfg(test)]
mod compare_tests;

#[cfg(test)]
mod tests;
