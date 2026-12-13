pub fn simulator(bin: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(bin).unwrap();
    let path = bin.join(if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    });
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/model_local/server.rs");
    let result =
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .current_dir(bin)
            .args(["--edition", "2021"])
            .arg(src)
            .arg("-o")
            .arg(&path)
            .output()
            .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    path
}
