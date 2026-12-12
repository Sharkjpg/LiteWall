//! Hex-dump the head of a `.tex` from a preset: `rawtex <preset dir> <material name> [bytes]`
use litewall::we::{pkg::Pkg, vfs::Vfs};
use std::path::Path;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let dir = Path::new(&a[0]);
    let vfs = Vfs::new(Some(dir), Pkg::open(&dir.join("scene.pkg")).ok(), None);
    let b = vfs
        .read(&format!("materials/{}.tex", a[1]))
        .expect("not found");
    let n: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(128);
    println!("{} bytes", b.len());
    for (i, c) in b[..n.min(b.len())].chunks(16).enumerate() {
        let hex: Vec<String> = c.iter().map(|x| format!("{x:02x}")).collect();
        let txt: String = c
            .iter()
            .map(|&x| {
                if (32..127).contains(&x) {
                    x as char
                } else {
                    '.'
                }
            })
            .collect();
        println!("{:04x}  {:<48} {txt}", i * 16, hex.join(" "));
    }
}
