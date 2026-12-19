//! GPU memory attribution: byte sizes of the resources LiteWall itself holds, grouped by
//! category, so `litewall vram` can compare them with the process's dedicated-memory usage
//! reported by DXGI (`IDXGIAdapter3::QueryVideoMemoryInfo`). Whatever DXGI reports beyond
//! the tracked total is driver/runtime memory (shader caches, Media Foundation internals,
//! allocation granularity) that LiteWall does not allocate directly.
//!
//! Platform-neutral: formats are DXGI_FORMAT numbers, so the size maths is unit-tested on
//! every platform.

use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Bits per pixel (or per block texel for BC formats) of the DXGI formats LiteWall creates.
/// Returns (bits, block_bytes): block_bytes is non-zero for 4x4 block-compressed formats.
fn format_bits(fmt: u32) -> (u32, u32) {
    match fmt {
        2 => (128, 0),                                    // R32G32B32A32_FLOAT
        10 => (64, 0),                                    // R16G16B16A16_FLOAT
        24 | 28 | 29 | 87 | 88 | 91 => (32, 0), // R10G10B10A2, RGBA8(+sRGB), BGRA8/X8(+sRGB)
        34 => (32, 0),                          // R16G16_FLOAT
        49 => (16, 0),                          // R8G8_UNORM
        54 => (16, 0),                          // R16_FLOAT
        61 => (8, 0),                           // R8_UNORM
        103 => (12, 0),                         // NV12 (Y + half-res interleaved UV)
        104 => (24, 0),                         // P010
        71 | 72 | 80 | 81 => (0, 8),            // BC1, BC4
        74 | 75 | 77 | 78 | 83 | 84 | 98 | 99 => (0, 16), // BC2, BC3, BC5, BC7
        _ => (32, 0),
    }
}

/// Bytes of a 2D texture (all mips and array slices), ignoring driver padding/alignment.
pub fn tex_bytes(fmt: u32, width: u32, height: u32, mips: u32, array: u32) -> u64 {
    let (bits, block) = format_bits(fmt);
    let (mut w, mut h) = (width.max(1) as u64, height.max(1) as u64);
    let mut total = 0u64;
    for _ in 0..mips.max(1) {
        total += if block > 0 {
            w.div_ceil(4) * h.div_ceil(4) * block as u64
        } else {
            (w * h * bits as u64).div_ceil(8)
        };
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total * array.max(1) as u64
}

/// Tracked GPU allocations by category: (count, bytes).
#[derive(Default, Debug, Clone)]
pub struct Ledger {
    pub items: BTreeMap<&'static str, (u64, u64)>,
}

impl Ledger {
    pub fn add(&mut self, category: &'static str, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let e = self.items.entry(category).or_default();
        e.0 += 1;
        e.1 += bytes;
    }

    pub fn total(&self) -> u64 {
        self.items.values().map(|v| v.1).sum()
    }

    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        for (k, (n, b)) in &self.items {
            m.insert(
                k.to_string(),
                json!({"count": n, "mb": *b as f64 / 1048576.0}),
            );
        }
        Value::Object(m)
    }
}

/// A cache of GPU resources keyed by shape, where each entry remembers the draw generation
/// that last used it. Entries a scene stopped asking for (e.g. sizes an animated layer has
/// scaled past) are evicted after `keep` generations instead of living until the next pause.
pub struct GenPool<K, V> {
    entries: std::collections::HashMap<K, (V, u64)>,
    generation: u64,
    keep: u64,
}

impl<K: std::hash::Hash + Eq + Clone, V> GenPool<K, V> {
    pub fn new(keep: u64) -> Self {
        GenPool {
            entries: Default::default(),
            generation: 0,
            keep,
        }
    }

    /// Start a new draw; evict entries unused for more than `keep` generations.
    pub fn next_generation(&mut self) {
        self.generation += 1;
        let (g, keep) = (self.generation, self.keep);
        self.entries.retain(|_, (_, last)| g - *last <= keep);
    }

    /// Get the entry for `key`, creating it with `make` if missing; marks it used.
    pub fn get_or_try_insert<E>(
        &mut self,
        key: K,
        make: impl FnOnce() -> Result<V, E>,
    ) -> Result<&V, E> {
        let g = self.generation;
        if !self.entries.contains_key(&key) {
            let v = make()?;
            self.entries.insert(key.clone(), (v, g));
        }
        let e = self.entries.get_mut(&key).unwrap();
        e.1 = g;
        Ok(&e.0)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(k, (v, _))| (k, v))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Offscreen effect extents snap up to 8-pixel steps above 64 px, so a layer whose
/// on-screen footprint animates reuses the same targets for several frames instead of
/// allocating a new pair every frame. At most 7 px larger than the footprint (<1% at the
/// sizes where it applies); the result is resampled onto the layer quad either way.
pub fn snap_extent(v: u32) -> u32 {
    if v <= 64 {
        v.max(1)
    } else {
        v.div_ceil(8) * 8
    }
}

/// Next mip level of a tightly packed RGBA8 image: 2x2 box filter (edge texels repeat for
/// odd sizes), the same filter `GenerateMips` applies, done on the CPU so the texture can be
/// uploaded IMMUTABLE without a render-target binding.
pub fn half_rgba(w: u32, h: u32, src: &[u8]) -> (u32, u32, Vec<u8>) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    let px =
        |x: u32, y: u32, c: usize| src[((y.min(h - 1) * w + x.min(w - 1)) * 4) as usize + c] as u32;
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = (x * 2, y * 2);
            for c in 0..4 {
                let sum =
                    px(sx, sy, c) + px(sx + 1, sy, c) + px(sx, sy + 1, c) + px(sx + 1, sy + 1, c);
                out[((y * nw + x) * 4) as usize + c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    (nw, nh, out)
}

pub fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_sizes() {
        // 2560x1440 BGRA8 swapchain buffer: 14.06 MiB.
        assert_eq!(tex_bytes(87, 2560, 1440, 1, 1), 2560 * 1440 * 4);
        // RGBA16F doubles it.
        assert_eq!(tex_bytes(10, 2560, 1440, 1, 1), 2560 * 1440 * 8);
        // Full mip chain of a 4x4 RGBA8: 64 + 16 + 4 bytes.
        assert_eq!(tex_bytes(28, 4, 4, 3, 1), 84);
        // BC1 4096x4096 single mip: 8 MiB; BC3/BC7: 16 MiB.
        assert_eq!(tex_bytes(71, 4096, 4096, 1, 1), 8 << 20);
        assert_eq!(tex_bytes(77, 4096, 4096, 1, 1), 16 << 20);
        // BC mips below 4x4 still take one block.
        assert_eq!(tex_bytes(71, 4, 4, 3, 1), 24);
        // NV12 1440p decoder array of 12 slices.
        assert_eq!(tex_bytes(103, 2560, 1440, 1, 12), 2560 * 1440 * 3 / 2 * 12);
    }

    #[test]
    fn gen_pool_evicts_only_stale_entries() {
        let mut p: GenPool<u32, &str> = GenPool::new(2);
        let mut made = 0;
        for frame in 0..10u32 {
            p.next_generation();
            // A steady target used every frame and an animated one that changes size.
            p.get_or_try_insert::<()>(0, || {
                made += 1;
                Ok("steady")
            })
            .unwrap();
            p.get_or_try_insert::<()>(100 + frame, || Ok("animated"))
                .unwrap();
        }
        assert_eq!(made, 1, "steady entry must be reused");
        // steady + the animated sizes of the last `keep`+1 generations.
        assert_eq!(p.len(), 1 + 3);
        // Reusing an existing key after a quiet stretch (no generations) keeps it.
        p.get_or_try_insert::<()>(0, || panic!("steady entry was evicted"))
            .unwrap();
        p.clear();
        assert!(p.is_empty());
    }

    #[test]
    fn snapped_extents_cover_and_stay_close() {
        assert_eq!(snap_extent(0), 1);
        assert_eq!(snap_extent(64), 64);
        assert_eq!(snap_extent(65), 72);
        assert_eq!(snap_extent(1000), 1000);
        assert_eq!(snap_extent(1001), 1008);
        for v in 1..5000 {
            let s = snap_extent(v);
            assert!(s >= v && s - v < 8);
        }
    }

    #[test]
    fn half_rgba_box_filters_and_handles_odd_sizes() {
        // 2x2 → 1x1 average (rounded).
        let src = [
            0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255,
        ];
        assert_eq!(half_rgba(2, 2, &src), (1, 1, vec![128, 128, 128, 128]));
        // 3x1 → 1x1: only the first two texels contribute; no out-of-bounds read.
        let src = [10, 0, 0, 0, 30, 0, 0, 0, 200, 0, 0, 0];
        assert_eq!(half_rgba(3, 1, &src).2[0], 20);
        // 1x1 stays 1x1.
        assert_eq!(half_rgba(1, 1, &[1, 2, 3, 4]), (1, 1, vec![1, 2, 3, 4]));
        // A full chain of a 5x3 image ends at 1x1.
        let (mut w, mut h, mut d) = (5, 3, vec![7u8; 5 * 3 * 4]);
        while w > 1 || h > 1 {
            (w, h, d) = half_rgba(w, h, &d);
            assert!(d.iter().all(|&v| v == 7));
        }
        assert_eq!((w, h), (1, 1));
    }

    #[test]
    fn ledger_groups_by_category() {
        let mut l = Ledger::default();
        l.add("a", 10);
        l.add("a", 5);
        l.add("b", 1);
        l.add("c", 0);
        assert_eq!(l.items["a"], (2, 15));
        assert_eq!(l.total(), 16);
        assert!(!l.items.contains_key("c"));
    }
}
