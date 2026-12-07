//! The key service's production closure stays native: no interpreter, no
//! subprocess, no HTTP or remote custody proxy, no async runtime or database.

use std::path::Path;

fn sources(directory: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else {
            let name = path.to_string_lossy().into_owned();
            assert!(name.ends_with(".rs"), "non-Rust runtime material: {name}");
            out.push((name, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

#[test]
fn production_source_has_no_interpreter_subprocess_or_proxy() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    assert!(files.iter().any(|(name, _)| name.ends_with("main.rs")));
    for (name, source) in &files {
        for forbidden in [
            "std::process::Command",
            "process::Command",
            "Command::new",
            "node",
            "python",
            "reqwest",
            "hyper",
            "tokio",
            "sqlx",
            "dlopen",
        ] {
            let hit = source
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .any(|line| line.contains(forbidden));
            assert!(!hit, "{name} uses {forbidden}");
        }
    }
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let dependencies: Vec<&str> = manifest
        .split("[dependencies]")
        .nth(1)
        .unwrap()
        .split("\n[")
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.trim()))
        .filter(|name| !name.is_empty() && !name.starts_with('#'))
        .collect();
    let mut sorted = dependencies.clone();
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        [
            "aes-gcm",
            "base64.workspace",
            "getrandom",
            "libc",
            "sha2.workspace",
            "zeroize"
        ],
        "the key-service dependency closure changed; review it before widening"
    );
    assert!(!manifest.contains("[dev-dependencies]"));
}
