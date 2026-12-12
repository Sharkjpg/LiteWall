//! Dump `.tex` headers from a preset: `cargo run --example texinfo -- <preset dir> <name>...`
use litewall::we::{pkg::Pkg, tex, vfs::Vfs};
use std::path::Path;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let dir = Path::new(&a[0]);
    let pkg = Pkg::open(&dir.join("scene.pkg")).ok();
    let vfs = Vfs::new(Some(dir), pkg, None);
    for name in &a[1..] {
        let path = format!("materials/{name}.tex");
        let Some(b) = vfs.read(&path) else {
            println!("{path}: not found");
            continue;
        };
        match tex::parse(&b) {
            Ok(t) => {
                let m: Vec<_> = t
                    .images
                    .iter()
                    .map(|i| {
                        i.iter()
                            .map(|m| (m.width, m.height, m.data.len()))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                println!("{path}: {} bytes fmt={:?} flags={} tex={}x{} img={}x{} image_format={} mp4={} mips={:?}", b.len(), t.format, t.flags, t.tex_width, t.tex_height, t.image_width, t.image_height, t.image_format, t.is_mp4, &m[..m.len().min(2)]);
            }
            Err(e) => println!("{path}: {e}"),
        }
    }
}
