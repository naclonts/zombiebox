use std::{env, fs, path::PathBuf};
fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../../content/story/scenarios");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let entries: Vec<_> = files
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    let generated = format!(
        "pub const SCENARIO_CATALOG_JSON: &str = {:?};",
        format!("[{}]", entries.join(","))
    );
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("scenarios.rs"),
        generated,
    )
    .unwrap();
}
