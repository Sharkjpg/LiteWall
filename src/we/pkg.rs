//! Wallpaper Engine `.pkg` archives (`PKGV00xx`).
//!
//! Layout (little endian), as documented by RePKG / linux-wallpaperengine:
//! ```text
//! u32 len, [len] bytes   version string, e.g. "PKGV0001" .. "PKGV0024"
//! u32 count
//! count x { u32 len, [len] bytes name; u32 offset; u32 size }
//! file data; each entry at header_end + offset
//! ```
//! Entries are read lazily from disk (scene packages can be hundreds of MB).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub offset: u64,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct Pkg {
    pub path: PathBuf,
    pub version: String,
    pub data_start: u64,
    pub entries: BTreeMap<String, Entry>,
}

const MAX_ENTRIES: u32 = 1_000_000;
const MAX_NAME: u32 = 4096;

struct Cursor<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> Cursor<'a> {
    fn u32(&mut self) -> Result<u32, String> {
        let s = self
            .b
            .get(self.o..self.o + 4)
            .ok_or("pkg: truncated header")?;
        self.o += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    }
    fn string(&mut self, max: u32) -> Result<String, String> {
        let n = self.u32()?;
        if n > max {
            return Err(format!("pkg: string length {n} too large"));
        }
        let s = self
            .b
            .get(self.o..self.o + n as usize)
            .ok_or("pkg: truncated string")?;
        self.o += n as usize;
        Ok(String::from_utf8_lossy(s).into_owned())
    }
}

/// Parse a package header from the start of the file. `head` must contain the whole header
/// (the caller retries with a bigger buffer on "truncated").
pub fn parse_header(
    head: &[u8],
    total_len: u64,
) -> Result<(String, u64, BTreeMap<String, Entry>), String> {
    let mut c = Cursor { b: head, o: 0 };
    let version = c.string(64)?;
    if !version.starts_with("PKGV") {
        return Err(format!(
            "not a Wallpaper Engine package (magic {version:?})"
        ));
    }
    let count = c.u32()?;
    if count > MAX_ENTRIES {
        return Err(format!("pkg: absurd entry count {count}"));
    }
    let mut raw = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let name = c.string(MAX_NAME)?;
        let offset = c.u32()? as u64;
        let size = c.u32()?;
        raw.push((name, offset, size));
    }
    let data_start = c.o as u64;
    let mut entries = BTreeMap::new();
    for (name, offset, size) in raw {
        if data_start + offset + size as u64 > total_len {
            return Err(format!("pkg: entry {name} extends past end of file"));
        }
        entries.insert(name.replace('\\', "/"), Entry { offset, size });
    }
    Ok((version, data_start, entries))
}

impl Pkg {
    pub fn open(path: &Path) -> Result<Pkg, String> {
        use std::io::Read;
        let mut f =
            std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        let mut want = 64 * 1024usize;
        loop {
            let n = want.min(len as usize);
            let mut head = vec![0u8; n];
            use std::io::Seek;
            f.seek(std::io::SeekFrom::Start(0))
                .map_err(|e| e.to_string())?;
            f.read_exact(&mut head)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            match parse_header(&head, len) {
                Ok((version, data_start, entries)) => {
                    return Ok(Pkg {
                        path: path.to_path_buf(),
                        version,
                        data_start,
                        entries,
                    });
                }
                Err(e) if e.contains("truncated") && (n as u64) < len => want *= 4,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        #[cfg(unix)]
        use std::os::unix::fs::FileExt;
        #[cfg(windows)]
        use std::os::windows::fs::FileExt;
        let e = self.entries.get(name)?;
        let f = std::fs::File::open(&self.path).ok()?;
        let mut buf = vec![0u8; e.size as usize];
        let mut done = 0usize;
        while done < buf.len() {
            let off = self.data_start + e.offset + done as u64;
            #[cfg(windows)]
            let n = f.seek_read(&mut buf[done..], off).ok()?;
            #[cfg(unix)]
            let n = f.read_at(&mut buf[done..], off).ok()?;
            if n == 0 {
                return None;
            }
            done += n;
        }
        Some(buf)
    }
}

/// Build a package in memory (tests and tooling).
pub fn build(version: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let put_str = |o: &mut Vec<u8>, s: &str| {
        o.extend_from_slice(&(s.len() as u32).to_le_bytes());
        o.extend_from_slice(s.as_bytes());
    };
    put_str(&mut out, version);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    let mut off = 0u32;
    for (name, data) in files {
        put_str(&mut out, name);
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        off += data.len() as u32;
    }
    for (_, data) in files {
        out.extend_from_slice(data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_in_memory() {
        let bytes = build(
            "PKGV0019",
            &[("scene.json", b"{}"), ("materials/a.tex", b"0123456789")],
        );
        let (v, start, e) = parse_header(&bytes, bytes.len() as u64).unwrap();
        assert_eq!(v, "PKGV0019");
        assert_eq!(e.len(), 2);
        let a = &e["materials/a.tex"];
        let s = (start + a.offset) as usize;
        assert_eq!(&bytes[s..s + a.size as usize], b"0123456789");
    }

    #[test]
    fn roundtrip_on_disk() {
        let bytes = build(
            "PKGV0001",
            &[("x/y.json", b"[1,2,3]"), ("big.bin", &vec![7u8; 300_000])],
        );
        let dir = std::env::temp_dir().join(format!("litewall-pkg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.pkg");
        std::fs::write(&p, &bytes).unwrap();
        let pkg = Pkg::open(&p).unwrap();
        assert_eq!(pkg.read("x/y.json").unwrap(), b"[1,2,3]");
        assert_eq!(pkg.read("big.bin").unwrap().len(), 300_000);
        assert!(pkg.read("missing").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        assert!(parse_header(b"\x08\x00\x00\x00NOTAPKG!\x00\x00\x00\x00", 16).is_err());
        let bytes = build("PKGV0001", &[("a", b"abc")]);
        // Truncated header.
        assert!(parse_header(&bytes[..10], bytes.len() as u64)
            .unwrap_err()
            .contains("truncated"));
        // Entry beyond EOF.
        assert!(parse_header(&bytes, 5).is_err());
        // Absurd length.
        assert!(parse_header(&[0xff, 0xff, 0xff, 0x7f], 100).is_err());
    }

    #[test]
    #[ignore = "needs a real Wallpaper Engine workshop scene.pkg"]
    fn real_workshop_pkg() {
        let p =
            Path::new(r"D:\Steam Library\steamapps\workshop\content\431960\1108082133\scene.pkg");
        let pkg = Pkg::open(p).unwrap();
        assert_eq!(pkg.version, "PKGV0001");
        assert_eq!(pkg.entries.len(), 19);
        let sj = pkg.read("scene.json").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&sj).unwrap();
        assert!(v["objects"].is_array());
    }
}
