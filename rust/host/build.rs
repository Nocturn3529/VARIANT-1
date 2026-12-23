use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path};

fn main() {
    let worker_root = Path::new("../../worker");
    let inputs = worker_root.join("worker_sources.txt");
    println!("cargo:rerun-if-changed={}", inputs.display());
    let list = fs::read_to_string(inputs).expect("missing worker source list");
    let mut names = HashSet::new();
    let mut contract = Sha256::new();
    for name in list.lines() {
        assert!(
            !name.is_empty()
                && name.trim() == name
                && !name.contains('\\')
                && Path::new(name)
                    .components()
                    .all(|v| matches!(v, Component::Normal(_)))
                && names.insert(name),
            "invalid worker input"
        );
        let path = worker_root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let source = fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("missing worker input {name}: {err}"))
            .replace("\r\n", "\n");
        let checksum = Sha256::digest(source.as_bytes());
        contract.update(format!("{name}\0{checksum:x}\n"));
    }
    assert!(names.contains("kernel_runtime/native_worker.py"));
    println!(
        "cargo:rustc-env=VARIANT1_WORKER_CONTRACT={:x}",
        contract.finalize()
    );
}
