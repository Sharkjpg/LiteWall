//! List scene objects by kind: `cargo run --example sceneobjs -- <preset dir>`
use litewall::we::{pkg::Pkg, vfs::Vfs};
use std::path::Path;
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let dir = Path::new(&dir);
    let pj: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("project.json")).unwrap()).unwrap();
    let file = pj["file"].as_str().unwrap_or("scene.json");
    let stem = Path::new(file)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let pkg = Pkg::open(&dir.join(format!("{stem}.pkg")))
        .or_else(|_| Pkg::open(&dir.join("scene.pkg")))
        .ok();
    let vfs = Vfs::new(Some(dir), pkg, None);
    let v = vfs.read_json(file).unwrap();
    for o in v["objects"].as_array().unwrap() {
        let keys: Vec<&String> = o
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| {
                ["image", "model", "particle", "text", "sound", "light"].contains(&k.as_str())
            })
            .collect();
        let what: Vec<String> = keys
            .iter()
            .map(|k| {
                format!(
                    "{k}={}",
                    o[k.as_str()]
                        .to_string()
                        .chars()
                        .take(70)
                        .collect::<String>()
                )
            })
            .collect();
        println!(
            "#{} {:?} {}",
            o["id"],
            o["name"].as_str().unwrap_or(""),
            what.join(" ")
        );
    }
}
