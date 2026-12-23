use super::*;

#[test]
fn comparison_does_not_pass_the_regular_profile_to_the_desktop() -> Result<()> {
    let args = Args::parse(
        ["--release", "--compare-profiles"].map(Into::into),
        Some("ordinary".into()),
    )?;
    assert!(args.compare && args.release && !args.check && !args.trial && args.data.is_none());
    let app = desktop(Path::new("root"), Path::new("ui"), Path::new("host"), &args);
    assert_eq!(
        app.get_args().collect::<Vec<_>>(),
        [OsStr::new("--compare-profiles")]
    );
    let vars = app.get_envs().collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(vars[OsStr::new("VARIANT1_NATIVE_DATA_DIR")], None);
    assert_eq!(
        vars[OsStr::new("VARIANT1_RUST_HOST")],
        Some(OsStr::new("host"))
    );
    Ok(())
}

#[test]
fn comparison_cannot_mix_with_an_ordinary_launch_or_a_trial() {
    for args in [
        vec!["--compare-profiles", "--compare-profiles"],
        vec!["--check", "--compare-profiles"],
        vec!["--compare-profiles", "--check"],
        vec!["--compare-profiles", "--trial-profile", "copy"],
        vec!["--profile-dir", "data", "--compare-profiles"],
        vec!["--compare-profiles", "unexpected"],
        vec!["--Compare-Profiles"],
    ] {
        assert!(Args::parse(args.into_iter().map(Into::into), None).is_err());
    }
}
