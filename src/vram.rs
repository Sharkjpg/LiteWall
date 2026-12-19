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
