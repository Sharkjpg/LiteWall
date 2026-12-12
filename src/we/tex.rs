//! Wallpaper Engine `.tex` textures.
//!
//! Format reference: RePKG (notscuffed/repkg) and linux-wallpaperengine.
//! ```text
//! "TEXV0005\0"  "TEXI0001\0"
//! i32 format   (0 RGBA8888, 4 DXT5, 6 DXT3, 7 DXT1, 8 RG88, 9 R8)
//! i32 flags    (1 no-interpolation, 2 clamp UVs, 4 animated sprite sheet "gif")
//! i32 texture_width, texture_height   (power-of-two padded size)
//! i32 image_width, image_height       (visible content size)
//! u32 unknown
//! "TEXB000N\0"  N = 1..4
//! i32 image_count
//! v3: i32 freeimage_format          (-1 = raw pixels, else an encoded file e.g. PNG/JPEG)
//! v4: i32 freeimage_format, i32 is_mp4
//! image_count x { i32 mip_count; mip_count x mip }
//!   v1 mip: i32 w, i32 h, i32 size, bytes
//!   v2+ mip: i32 w, i32 h, i32 lz4, i32 decompressed_size, i32 size, bytes (LZ4 block if lz4)
//! flags & 4: "TEXS000N\0" i32 frame_count, (v3: i32 w, i32 h), frames:
//!   { i32 image, f32 frametime, x, y, width, width_y, height_x, height }  (v1 uses i32 for the rects)
//! ```

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TexFormat {
    Rgba8888,
    Dxt5,
    Dxt3,
    Dxt1,
    Rg88,
    R8,
    Unknown(i32),
}

impl TexFormat {
    pub fn from_i32(v: i32) -> TexFormat {
        match v {
            0 => TexFormat::Rgba8888,
            4 => TexFormat::Dxt5,
            6 => TexFormat::Dxt3,
            7 => TexFormat::Dxt1,
            8 => TexFormat::Rg88,
            9 => TexFormat::R8,
            o => TexFormat::Unknown(o),
        }
    }
    /// Bytes for a `w x h` mip in this raw format.
    pub fn mip_bytes(self, w: u32, h: u32) -> Option<usize> {
        let (bw, bh) = (w.div_ceil(4) as usize, h.div_ceil(4) as usize);
        Some(match self {
            TexFormat::Rgba8888 => w as usize * h as usize * 4,
            TexFormat::Rg88 => w as usize * h as usize * 2,
            TexFormat::R8 => w as usize * h as usize,
            TexFormat::Dxt1 => bw * bh * 8,
            TexFormat::Dxt3 | TexFormat::Dxt5 => bw * bh * 16,
            TexFormat::Unknown(_) => return None,
        })
    }
    pub fn is_block_compressed(self) -> bool {
        matches!(self, TexFormat::Dxt1 | TexFormat::Dxt3 | TexFormat::Dxt5)
    }
}

pub const FLAG_NO_INTERP: i32 = 1;
pub const FLAG_VIDEO: i32 = 32;
pub const FLAG_CLAMP: i32 = 2;
pub const FLAG_SPRITESHEET: i32 = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    /// Decompressed payload: raw pixels in `Tex::format`, or an encoded image file when
    /// `Tex::image_format != -1`, or MP4 bytes when `Tex::is_mp4`.
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpriteFrame {
    pub image: u32,
    pub frametime: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub width_y: f32,
    pub height_x: f32,
    pub height: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tex {
    pub format: TexFormat,
    pub flags: i32,
    pub tex_width: u32,
    pub tex_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub container_version: u32,
    /// FreeImage format id; -1 means raw pixels.
    pub image_format: i32,
    pub is_mp4: bool,
    /// images[i][mip]
    pub images: Vec<Vec<Mip>>,
    pub frames: Vec<SpriteFrame>,
    /// Sprite sheet frame size (TEXS0003).
    pub sprite_size: Option<(u32, u32)>,
}

struct R<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> R<'a> {
    fn need(&self, n: usize) -> Result<(), String> {
        if self.o + n > self.b.len() {
            Err(format!("tex: truncated at byte {} (need {n} more)", self.o))
        } else {
            Ok(())
        }
    }
    fn i32(&mut self) -> Result<i32, String> {
        self.need(4)?;
        let v = i32::from_le_bytes(self.b[self.o..self.o + 4].try_into().unwrap());
        self.o += 4;
        Ok(v)
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.i32()? as u32))
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        self.need(n)?;
        let s = &self.b[self.o..self.o + n];
        self.o += n;
        Ok(s)
    }
    /// Null-terminated string of at most `max` bytes (terminator consumed).
    fn nstring(&mut self, max: usize) -> Result<String, String> {
        let start = self.o;
        while self.o < self.b.len() && self.o - start < max {
            if self.b[self.o] == 0 {
                let s = String::from_utf8_lossy(&self.b[start..self.o]).into_owned();
                self.o += 1;
                return Ok(s);
            }
            self.o += 1;
        }
        Err(format!("tex: unterminated magic at byte {start}"))
    }
    fn dim(&mut self, what: &str) -> Result<u32, String> {
        let v = self.i32()?;
        if !(0..=65536).contains(&v) {
            return Err(format!("tex: bad {what} {v}"));
        }
        Ok(v as u32)
    }
}

const MAX_PAYLOAD: usize = 1 << 30;

pub fn parse(b: &[u8]) -> Result<Tex, String> {
    let mut r = R { b, o: 0 };
    let texv = r.nstring(16)?;
    if texv == "TEXV0004" {
        return parse_v4(r);
    }
    if texv != "TEXV0005" {
        return Err(format!(
            "tex: unsupported container {texv:?} (TEXV0004/TEXV0005 only)"
        ));
    }
    let texi = r.nstring(16)?;
    if texi != "TEXI0001" {
        return Err(format!("tex: unsupported header {texi:?}"));
    }
    let format = TexFormat::from_i32(r.i32()?);
    let flags = r.i32()?;
    let tex_width = r.dim("texture width")?;
    let tex_height = r.dim("texture height")?;
    let image_width = r.dim("image width")?;
    let image_height = r.dim("image height")?;
    let _unk = r.i32()?;

    let texb = r.nstring(16)?;
    let container_version = match texb.as_str() {
        "TEXB0001" => 1,
        "TEXB0002" => 2,
        "TEXB0003" => 3,
        "TEXB0004" => 4,
        o => return Err(format!("tex: unsupported image container {o:?}")),
    };
    let image_count = r.i32()?;
    if !(0..=4096).contains(&image_count) {
        return Err(format!("tex: bad image count {image_count}"));
    }
    let mut image_format = -1;
    let mut is_mp4 = false;
    if container_version >= 3 {
        image_format = r.i32()?;
    }
    if container_version == 4 {
        is_mp4 = r.i32()? == 1;
    }
    let mut images = Vec::with_capacity(image_count as usize);
    for _ in 0..image_count {
        let mip_count = r.i32()?;
        if !(0..=32).contains(&mip_count) {
            return Err(format!("tex: bad mip count {mip_count}"));
        }
        let mut mips = Vec::with_capacity(mip_count as usize);
        for _ in 0..mip_count {
            let width = r.dim("mip width")?;
            let height = r.dim("mip height")?;
            let (lz4, decompressed) = if container_version >= 2 {
                let lz4 = r.i32()? == 1;
                let d = r.i32()?;
                (lz4, d.max(0) as usize)
            } else {
                (false, 0)
            };
            let size = r.i32()?;
            if size < 0 || size as usize > MAX_PAYLOAD || decompressed > MAX_PAYLOAD {
                return Err(format!("tex: bad mip size {size}/{decompressed}"));
            }
            let raw = r.bytes(size as usize)?;
            let data = if lz4 {
                lz4_flex::block::decompress(raw, decompressed)
                    .map_err(|e| format!("tex: LZ4: {e}"))?
            } else {
                raw.to_vec()
            };
            mips.push(Mip {
                width,
                height,
                data,
            });
        }
        images.push(mips);
    }

    // Video textures (flag 32) embed an MP4 file. Older containers carry no is_mp4 field.
    if flags & FLAG_VIDEO != 0
        || images
            .first()
            .and_then(|i| i.first())
            .is_some_and(|m| m.data.get(4..8) == Some(b"ftyp"))
    {
        is_mp4 = true;
    }

    let mut frames = Vec::new();
    let mut sprite_size = None;
    if flags & FLAG_SPRITESHEET != 0 && r.o < b.len() {
        let texs = r.nstring(16)?;
        let v = match texs.as_str() {
            "TEXS0001" => 1,
            "TEXS0002" => 2,
            "TEXS0003" => 3,
            o => return Err(format!("tex: unsupported frame info {o:?}")),
        };
        let n = r.i32()?;
        if !(0..=100_000).contains(&n) {
            return Err(format!("tex: bad frame count {n}"));
        }
        if v == 3 {
            let w = r.dim("sprite width")?;
            let h = r.dim("sprite height")?;
            sprite_size = Some((w, h));
        }
        for _ in 0..n {
            let image = r.i32()?.max(0) as u32;
            let frametime = r.f32()?;
            let mut vals = [0f32; 6];
            for v_ in vals.iter_mut() {
                *v_ = if v == 1 { r.i32()? as f32 } else { r.f32()? };
            }
            frames.push(SpriteFrame {
                image,
                frametime,
                x: vals[0],
                y: vals[1],
                width: vals[2],
                width_y: vals[3],
                height_x: vals[4],
                height: vals[5],
            });
        }
    }

    Ok(Tex {
        format,
        flags,
        tex_width,
        tex_height,
        image_width,
        image_height,
        container_version,
        image_format,
        is_mp4,
        images,
        frames,
        sprite_size,
    })
}

/// Early-editor `TEXV0004`: no TEXI/TEXB sections, one image of uncompressed v1 mips.
/// i32 format, flags, texture w/h, image w/h, mip_count, then mip_count x {w, h, size, bytes}.
fn parse_v4(mut r: R) -> Result<Tex, String> {
    let format = TexFormat::from_i32(r.i32()?);
    let flags = r.i32()?;
    let tex_width = r.dim("texture width")?;
    let tex_height = r.dim("texture height")?;
    let image_width = r.dim("image width")?;
    let image_height = r.dim("image height")?;
    let mip_count = r.i32()?;
    if !(1..=32).contains(&mip_count) {
        return Err(format!("tex: bad mip count {mip_count}"));
    }
    let mut mips = Vec::with_capacity(mip_count as usize);
    for _ in 0..mip_count {
        let width = r.dim("mip width")?;
        let height = r.dim("mip height")?;
        let size = r.i32()?;
        if size < 0 || size as usize > MAX_PAYLOAD {
            return Err(format!("tex: bad mip size {size}"));
        }
        mips.push(Mip {
            width,
            height,
            data: r.bytes(size as usize)?.to_vec(),
        });
    }
    Ok(Tex {
        format,
        flags: flags & !FLAG_SPRITESHEET,
        tex_width,
        tex_height,
        image_width,
        image_height,
        container_version: 1,
        image_format: -1,
        is_mp4: false,
        images: vec![mips],
        frames: vec![],
        sprite_size: None,
    })
}

#[test]
fn parses_texv0004() {
    let mut b = b"TEXV0004\0".to_vec();
    for v in [0i32, 2, 2, 2, 2, 2, 1, 2, 2, 16] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&[7; 16]);
    let t = parse(&b).unwrap();
    assert_eq!(
        (t.format, t.tex_width, t.image_height),
        (TexFormat::Rgba8888, 2, 2)
    );
    assert_eq!(t.decode_rgba().unwrap(), (2, 2, vec![7; 16]));
}

impl Tex {
    /// UV extent of the visible image inside the padded texture.
    pub fn uv_extent(&self) -> (f32, f32) {
        let fw = if self.tex_width > 0 {
            self.image_width as f32 / self.tex_width as f32
        } else {
            1.0
        };
        let fh = if self.tex_height > 0 {
            self.image_height as f32 / self.tex_height as f32
        } else {
            1.0
        };
        (fw.clamp(0.0, 1.0), fh.clamp(0.0, 1.0))
    }

    pub fn is_encoded(&self) -> bool {
        self.image_format != -1 && !self.is_mp4
    }

    /// Expand a raw mip of a non-block format to RGBA8. Returns None for BC formats.
    pub fn mip_to_rgba(&self, m: &Mip) -> Option<Vec<u8>> {
        let px = m.width as usize * m.height as usize;
        match self.format {
            TexFormat::Rgba8888 => (m.data.len() >= px * 4).then(|| m.data[..px * 4].to_vec()),
            TexFormat::Rg88 => (m.data.len() >= px * 2).then(|| {
                // WE uses RG88 as luminance + alpha.
                m.data[..px * 2]
                    .chunks_exact(2)
                    .flat_map(|c| [c[0], c[0], c[0], c[1]])
                    .collect()
            }),
            TexFormat::R8 => (m.data.len() >= px)
                .then(|| m.data[..px].iter().flat_map(|&l| [l, l, l, 255]).collect()),
            _ => None,
        }
    }

    /// Decode the first image to RGBA8 on the CPU (for previews, tests and tooling).
    /// Handles encoded (PNG/JPEG...), raw and DXT1/3/5 payloads.
    pub fn decode_rgba(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let m = self
            .images
            .first()
            .and_then(|i| i.first())
            .ok_or("tex: no image data")?;
        if self.is_mp4 {
            return Err("tex: MP4 video texture".into());
        }
        if self.is_encoded() {
            let img = image::load_from_memory(&m.data)
                .map_err(|e| format!("tex: embedded image: {e}"))?;
            let rgba = img.into_rgba8();
            return Ok((rgba.width(), rgba.height(), rgba.into_raw()));
        }
        if let Some(rgba) = self.mip_to_rgba(m) {
            return Ok((m.width, m.height, rgba));
        }
        if self.format.is_block_compressed() {
            return Ok((
                m.width,
                m.height,
                decode_bc(self.format, m.width, m.height, &m.data)?,
            ));
        }
        Err(format!("tex: unsupported pixel format {:?}", self.format))
    }
}

fn rgb565(c: u16) -> [u8; 3] {
    let r = ((c >> 11) & 31) as u32;
    let g = ((c >> 5) & 63) as u32;
    let b = (c & 31) as u32;
    [
        ((r * 527 + 23) >> 6) as u8,
        ((g * 259 + 33) >> 6) as u8,
        ((b * 527 + 23) >> 6) as u8,
    ]
}

fn bc1_colors(block: &[u8], force4: bool) -> [[u8; 4]; 4] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let (a, b) = (rgb565(c0), rgb565(c1));
    let mix = |x: u8, y: u8, wx: u32, wy: u32, d: u32| ((x as u32 * wx + y as u32 * wy) / d) as u8;
    if c0 > c1 || force4 {
        [
            [a[0], a[1], a[2], 255],
            [b[0], b[1], b[2], 255],
            [
                mix(a[0], b[0], 2, 1, 3),
                mix(a[1], b[1], 2, 1, 3),
                mix(a[2], b[2], 2, 1, 3),
                255,
            ],
            [
                mix(a[0], b[0], 1, 2, 3),
                mix(a[1], b[1], 1, 2, 3),
                mix(a[2], b[2], 1, 2, 3),
                255,
            ],
        ]
    } else {
        [
            [a[0], a[1], a[2], 255],
            [b[0], b[1], b[2], 255],
            [
                mix(a[0], b[0], 1, 1, 2),
                mix(a[1], b[1], 1, 1, 2),
                mix(a[2], b[2], 1, 1, 2),
                255,
            ],
            [0, 0, 0, 0],
        ]
    }
}

/// Minimal CPU BC1/BC2/BC3 decoder (GPU upload uses the compressed data directly; this is
/// for previews/tests).
pub fn decode_bc(fmt: TexFormat, w: u32, h: u32, data: &[u8]) -> Result<Vec<u8>, String> {
    let bs = if fmt == TexFormat::Dxt1 { 8 } else { 16 };
    let (bw, bh) = (w.div_ceil(4) as usize, h.div_ceil(4) as usize);
    if data.len() < bw * bh * bs {
        return Err("tex: BC payload too short".into());
    }
    let mut out = vec![0u8; w as usize * h as usize * 4];
    for by in 0..bh {
        for bx in 0..bw {
            let blk = &data[(by * bw + bx) * bs..][..bs];
            let (alpha_blk, color_blk) = if bs == 16 {
                (&blk[..8], &blk[8..])
            } else {
                (&blk[..0], blk)
            };
            let colors = bc1_colors(color_blk, bs == 16);
            let idx = u32::from_le_bytes(color_blk[4..8].try_into().unwrap());
            let mut alphas = [255u8; 16];
            if fmt == TexFormat::Dxt3 {
                for i in 0..16 {
                    let nib = (alpha_blk[i / 2] >> ((i % 2) * 4)) & 15;
                    alphas[i] = nib * 17;
                }
            } else if fmt == TexFormat::Dxt5 {
                let (a0, a1) = (alpha_blk[0] as u32, alpha_blk[1] as u32);
                let mut pal = [0u32; 8];
                pal[0] = a0;
                pal[1] = a1;
                if a0 > a1 {
                    for i in 1..7 {
                        pal[i + 1] = ((7 - i as u32) * a0 + i as u32 * a1) / 7;
                    }
                } else {
                    for i in 1..5 {
                        pal[i + 1] = ((5 - i as u32) * a0 + i as u32 * a1) / 5;
                    }
                    pal[6] = 0;
                    pal[7] = 255;
                }
                let mut bits: u64 = 0;
                for i in 0..6 {
                    bits |= (alpha_blk[2 + i] as u64) << (8 * i);
                }
                for (i, a) in alphas.iter_mut().enumerate() {
                    *a = pal[((bits >> (3 * i)) & 7) as usize] as u8;
                }
            }
            for py in 0..4 {
                for px in 0..4 {
                    let (x, y) = (bx * 4 + px, by * 4 + py);
                    if x >= w as usize || y >= h as usize {
                        continue;
                    }
                    let i = py * 4 + px;
                    let mut c = colors[((idx >> (2 * i)) & 3) as usize];
                    if bs == 16 {
                        c[3] = alphas[i];
                    }
                    out[(y * w as usize + x) * 4..][..4].copy_from_slice(&c);
                }
            }
        }
    }
    Ok(out)
}

/// Serialize a texture (tests/tooling). Mips are stored uncompressed unless `lz4`.
pub fn build(t: &Tex, lz4: bool) -> Vec<u8> {
    let mut o = Vec::new();
    let i = |o: &mut Vec<u8>, v: i32| o.extend_from_slice(&v.to_le_bytes());
    o.extend_from_slice(b"TEXV0005\0TEXI0001\0");
    let f = match t.format {
        TexFormat::Rgba8888 => 0,
        TexFormat::Dxt5 => 4,
        TexFormat::Dxt3 => 6,
        TexFormat::Dxt1 => 7,
        TexFormat::Rg88 => 8,
        TexFormat::R8 => 9,
        TexFormat::Unknown(v) => v,
    };
    for v in [
        f,
        t.flags,
        t.tex_width as i32,
        t.tex_height as i32,
        t.image_width as i32,
        t.image_height as i32,
        0,
    ] {
        i(&mut o, v);
    }
    o.extend_from_slice(format!("TEXB000{}\0", t.container_version).as_bytes());
    i(&mut o, t.images.len() as i32);
    if t.container_version >= 3 {
        i(&mut o, t.image_format);
    }
    if t.container_version == 4 {
        i(&mut o, t.is_mp4 as i32);
    }
    for img in &t.images {
        i(&mut o, img.len() as i32);
        for m in img {
            i(&mut o, m.width as i32);
            i(&mut o, m.height as i32);
            if t.container_version >= 2 {
                let payload = if lz4 {
                    lz4_flex::block::compress(&m.data)
                } else {
                    m.data.clone()
                };
                i(&mut o, lz4 as i32);
                i(&mut o, m.data.len() as i32);
                i(&mut o, payload.len() as i32);
                o.extend_from_slice(&payload);
            } else {
                i(&mut o, m.data.len() as i32);
                o.extend_from_slice(&m.data);
            }
        }
    }
    if t.flags & FLAG_SPRITESHEET != 0 {
        let v3 = t.sprite_size.is_some();
        o.extend_from_slice(if v3 { b"TEXS0003\0" } else { b"TEXS0002\0" });
        i(&mut o, t.frames.len() as i32);
        if let Some((w, h)) = t.sprite_size {
            i(&mut o, w as i32);
            i(&mut o, h as i32);
        }
        for fr in &t.frames {
            i(&mut o, fr.image as i32);
            for v in [
                fr.frametime,
                fr.x,
                fr.y,
                fr.width,
                fr.width_y,
                fr.height_x,
                fr.height,
            ] {
                o.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(format: TexFormat, v: u32, data: Vec<u8>, w: u32, h: u32) -> Tex {
        Tex {
            format,
            flags: FLAG_CLAMP,
            tex_width: w,
            tex_height: h,
            image_width: w,
            image_height: h,
            container_version: v,
            image_format: -1,
            is_mp4: false,
            images: vec![vec![Mip {
                width: w,
                height: h,
                data,
            }]],
            frames: vec![],
            sprite_size: None,
        }
    }

    #[test]
    fn rgba_roundtrip_all_container_versions() {
        let px: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        for v in 1..=4 {
            for lz4 in [false, true] {
                if v == 1 && lz4 {
                    continue;
                }
                let t = base(TexFormat::Rgba8888, v, px.clone(), 4, 4);
                let parsed = parse(&build(&t, lz4)).unwrap();
                assert_eq!(parsed, t, "v{v} lz4={lz4}");
                assert_eq!(parsed.decode_rgba().unwrap().2, px);
            }
        }
    }

    #[test]
    fn padded_texture_uv_extent() {
        let mut t = base(TexFormat::Rgba8888, 3, vec![0; 64 * 32 * 4], 64, 32);
        t.image_width = 48;
        t.image_height = 24;
        let p = parse(&build(&t, true)).unwrap();
        assert_eq!(p.uv_extent(), (0.75, 0.75));
    }

    #[test]
    fn r8_and_rg88_expand() {
        let t = base(TexFormat::R8, 2, vec![10, 20, 30, 40], 2, 2);
        assert_eq!(
            parse(&build(&t, false)).unwrap().decode_rgba().unwrap().2[..8],
            [10, 10, 10, 255, 20, 20, 20, 255]
        );
        let t = base(TexFormat::Rg88, 2, vec![50, 128, 60, 0, 1, 2, 3, 4], 2, 2);
        assert_eq!(
            parse(&build(&t, false)).unwrap().decode_rgba().unwrap().2[..8],
            [50, 50, 50, 128, 60, 60, 60, 0]
        );
    }

    #[test]
    fn dxt1_solid_block() {
        // c0 = pure red (0xF800), c1 = black, all indices 0 -> red.
        let blk = vec![0x00, 0xF8, 0x00, 0x00, 0, 0, 0, 0];
        let t = base(TexFormat::Dxt1, 3, blk, 4, 4);
        let (w, h, rgba) = parse(&build(&t, true)).unwrap().decode_rgba().unwrap();
        assert_eq!((w, h), (4, 4));
        assert!(rgba.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
    }

    #[test]
    fn dxt5_alpha_block() {
        // alpha0=255 alpha1=0, all alpha indices 1 -> alpha 0; color all white.
        let mut blk = vec![
            255u8,
            0,
            0b0100_1001,
            0b1001_0010,
            0b0010_0100,
            0b0100_1001,
            0b1001_0010,
            0b0010_0100,
        ];
        blk.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
        let t = base(TexFormat::Dxt5, 3, blk, 4, 4);
        let rgba = parse(&build(&t, false)).unwrap().decode_rgba().unwrap().2;
        assert!(
            rgba.chunks_exact(4).all(|p| p == [255, 255, 255, 0]),
            "{:?}",
            &rgba[..8]
        );
    }

    #[test]
    fn embedded_png() {
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 4]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut t = base(TexFormat::Rgba8888, 3, png, 4, 4);
        t.image_format = 13; // FIF_PNG
        t.images[0][0].width = 3;
        t.images[0][0].height = 2;
        let p = parse(&build(&t, true)).unwrap();
        assert!(p.is_encoded());
        let (w, h, rgba) = p.decode_rgba().unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(&rgba[..4], &[1, 2, 3, 4]);
    }

    #[test]
    fn spritesheet_frames() {
        let mut t = base(TexFormat::Rgba8888, 3, vec![0; 16], 2, 2);
        t.flags |= FLAG_SPRITESHEET;
        t.sprite_size = Some((1, 1));
        t.frames = vec![
            SpriteFrame {
                image: 0,
                frametime: 0.1,
                x: 0.0,
                y: 0.0,
                width: 1.0,
                width_y: 0.0,
                height_x: 0.0,
                height: 1.0,
            },
            SpriteFrame {
                image: 0,
                frametime: 0.1,
                x: 1.0,
                y: 0.0,
                width: 1.0,
                width_y: 0.0,
                height_x: 0.0,
                height: 1.0,
            },
        ];
        assert_eq!(parse(&build(&t, false)).unwrap(), t);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(b"").is_err());
        assert!(parse(b"TEXV0003\0")
            .unwrap_err()
            .contains("unsupported container"));
        let t = base(TexFormat::Rgba8888, 2, vec![0; 64], 4, 4);
        let b = build(&t, false);
        assert!(parse(&b[..b.len() - 5]).unwrap_err().contains("truncated"));
        // Corrupt LZ4 payload.
        let mut b = build(&t, true);
        let n = b.len();
        b[n - 3] ^= 0xff;
        b[n - 1] ^= 0xff;
        let _ = parse(&b); // must not panic
    }

    #[test]
    #[ignore = "needs real Wallpaper Engine workshop files"]
    fn real_workshop_textures() {
        let pkg = crate::we::pkg::Pkg::open(std::path::Path::new(
            r"D:\Steam Library\steamapps\workshop\content\431960\1108082133\scene.pkg",
        ))
        .unwrap();
        let t = parse(&pkg.read("materials/bg.tex").unwrap()).unwrap();
        assert_eq!(
            (t.tex_width, t.tex_height, t.image_width, t.image_height),
            (4096, 4096, 3840, 2160)
        );
        assert_eq!(t.format, TexFormat::Rgba8888);
        assert_eq!(t.images[0].len(), 11);
        assert_eq!(t.images[0][0].data.len(), 4096 * 4096 * 4);
    }
}
