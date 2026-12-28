use super::*;

#[test]
fn gate_uses_fresh_launch_bindings_after_inheritance() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut env = variant1_execution_hosts::filter_environment([
        ("VARIANT1_KERNEL_GATE_FILE".into(), "stale-file".into()),
        ("VARIANT1_KERNEL_GATE_TOKEN".into(), "stale-token".into()),
        ("VARIANT1_KERNEL_GATE_TIMEOUT_S".into(), "999".into()),
        ("VARIANT1_KERNEL_BRIDGE_SECRET".into(), "other-owner".into()),
        ("PYTHONEXECUTABLE".into(), "other-python".into()),
        ("__PyVenv_Launcher__".into(), "other-launcher".into()),
    ])
    .collect::<BTreeMap<_, _>>();
    assert!(env.is_empty());
    let gate = Gate::prepare(root.path(), &mut env)?;
    assert_eq!(env.len(), 3);
    assert_eq!(env["VARIANT1_KERNEL_GATE_TIMEOUT_S"], "30");
    assert_ne!(env["VARIANT1_KERNEL_GATE_TOKEN"], "stale-token");
    let path = Path::new(&env["VARIANT1_KERNEL_GATE_FILE"]);
    assert!(path
        .parent()
        .unwrap()
        .canonicalize()?
        .starts_with(root.path().canonicalize()?));
    assert!(!path.exists());
    gate.release()?;
    assert_eq!(
        std::fs::read_to_string(path)?,
        env["VARIANT1_KERNEL_GATE_TOKEN"]
    );
    Ok(())
}
