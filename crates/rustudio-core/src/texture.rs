//! Texture decoding to RGBA8: PNG, JPEG, BMP and TGA through the `image`
//! crate, DDS (BC1/BC2/BC3 and uncompressed RGB(A)) with a small built-in
//! decoder.
//!
//! Only the top mip level / first array slice of a DDS is decoded. All reads
//! are bounds-checked; malformed input yields `Err(String)`, never a panic.

/// A decoded image: RGBA8 pixels, row-major, top row first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

/// True when `bytes` begins with a valid BMP header (`BM` + known DIB header size).
pub fn is_bmp(bytes: &[u8]) -> bool {
    if bytes.len() < 26 || !bytes.starts_with(b"BM") {
        return false;
    }
    let dib = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124)
}

/// True when `bytes` looks like a valid TGA image (checked after fixed-magic
/// formats and Roblox XML/binary headers).
pub fn is_tga(bytes: &[u8]) -> bool {
    if bytes.len() < 18 {
        return false;
    }
    // Never mistake text/XML, binary .rbxm, or other container headers for TGA.
    if bytes.starts_with(b"<roblox")
        || bytes.starts_with(b"<?xml")
        || bytes.starts_with(b"GIF8")
        || bytes.starts_with(b"RIFF")
        || bytes.starts_with(b"\xabKTX")
    {
        return false;
    }
    let id_len = bytes[0] as usize;
    let color_map_type = bytes[1];
    let image_type = bytes[2];
    let cm_len = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;
    let cm_depth = bytes[7];
    let width = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let height = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
    let bpp = bytes[16];
    let desc = bytes[17];
    if color_map_type > 1 || !matches!(image_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return false;
    }
    if width == 0 || height == 0 || !matches!(bpp, 8 | 15 | 16 | 24 | 32) {
        return false;
    }
    if desc & 0xC0 != 0 {
        return false;
    }
    if color_map_type == 0 {
        if cm_len != 0 || cm_depth != 0 {
            return false;
        }
    } else if cm_len == 0 || !matches!(cm_depth, 15 | 16 | 24 | 32) {
        return false;
    }
    let palette_bytes = if color_map_type == 1 {
        cm_len.saturating_mul((cm_depth as usize).div_ceil(8))
    } else {
        0
    };
    let header_end = 18usize.saturating_add(id_len).saturating_add(palette_bytes);
    if bytes.len() <= header_end {
        return false;
    }
    if bytes.ends_with(b"TRUEVISION-XFILE.\0") {
        return true;
    }
    match image_type {
        // Uncompressed: require full pixel payload to avoid matching arbitrary blobs.
        1 | 2 | 3 => {
            let need = width
                .saturating_mul(height)
                .saturating_mul((bpp as usize).div_ceil(8));
            bytes.len() >= header_end.saturating_add(need)
        }
        // RLE: require valid origin/alpha bits and non-trivial payload.
        9 | 10 | 11 => (desc & 0x0F) <= 8 && bytes.len() > header_end + 1,
        _ => false,
    }
}

/// True when `bytes` matches an image format [`decode_with_orig_size`] supports
/// (PNG, JPEG, DDS, BMP or TGA).
pub fn is_supported_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"DDS ")
        || is_bmp(bytes)
        || is_tga(bytes)
}

/// Decodes PNG, JPEG, DDS, BMP or TGA bytes, detected by header, returning both
/// the decoded RGBA pixels (possibly downsampled on mobile browsers to
/// `mobile_max_dim`) and the original `[width, height]` of the source image
/// before downsampling.
pub fn decode_with_orig_size(bytes: &[u8], mobile_max_dim: u32) -> Result<(Rgba, [u32; 2]), String> {
    let img = if bytes.starts_with(b"\x89PNG") {
        decode_with_image(bytes, image::ImageFormat::Png)?
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        decode_with_image(bytes, image::ImageFormat::Jpeg)?
    } else if bytes.starts_with(b"DDS ") {
        decode_dds(bytes)?
    } else if is_bmp(bytes) {
        decode_with_image(bytes, image::ImageFormat::Bmp)?
    } else if is_tga(bytes) {
        decode_with_image(bytes, image::ImageFormat::Tga)?
    } else {
        let head: Vec<String> = bytes.iter().take(4).map(|b| format!("{b:02x}")).collect();
        return Err(format!(
            "texture: unrecognised format (first bytes: {})",
            head.join(" ")
        ));
    };
    let orig = [img.width, img.height];
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let img = if crate::rustudio_settings::mobile_ui() && mobile_max_dim > 0 {
        downsample_max(img, mobile_max_dim)
    } else {
        img
    };
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let _ = mobile_max_dim;
    Ok((img, orig))
}

/// Decodes PNG, JPEG or DDS bytes, detected by magic number.
pub fn decode(bytes: &[u8]) -> Result<Rgba, String> {
    let max_dim = if cfg!(target_os = "ios") {
        if crate::platform::ios_is_low_ram() { 256 } else { 512 }
    } else if cfg!(target_os = "android") {
        512
    } else {
        256
    };
    decode_with_orig_size(bytes, max_dim).map(|(img, _)| img)
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
fn downsample_max(mut img: Rgba, max_dim: u32) -> Rgba {
    while img.width > max_dim || img.height > max_dim {
        let nw = (img.width / 2).max(1);
        let nh = (img.height / 2).max(1);
        let mut out = vec![0u8; (nw * nh * 4) as usize];
        let sw = img.width as usize;
        let sh = img.height as usize;
        let src = &img.pixels;
        for y in 0..nh as usize {
            let y0 = (y * 2).min(sh - 1);
            let y1 = (y * 2 + 1).min(sh - 1);
            for x in 0..nw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let i00 = (y0 * sw + x0) * 4;
                let i10 = (y0 * sw + x1) * 4;
                let i01 = (y1 * sw + x0) * 4;
                let i11 = (y1 * sw + x1) * 4;
                let dst = (y * nw as usize + x) * 4;
                for c in 0..4 {
                    let sum = src[i00 + c] as u16
                        + src[i10 + c] as u16
                        + src[i01 + c] as u16
                        + src[i11 + c] as u16;
                    out[dst + c] = ((sum + 2) >> 2) as u8;
                }
            }
        }
        img = Rgba { width: nw, height: nh, pixels: out };
    }
    img
}

fn decode_with_image(bytes: &[u8], format: image::ImageFormat) -> Result<Rgba, String> {
    let img = image::load_from_memory_with_format(bytes, format)
        .map_err(|e| format!("texture: {format:?} decode failed: {e}"))?
        .into_rgba8();
    Ok(Rgba {
        width: img.width(),
        height: img.height(),
        pixels: img.into_raw(),
    })
}

// ---------------------------------------------------------------------------
// DDS
// ---------------------------------------------------------------------------

const DDPF_ALPHAPIXELS: u32 = 0x1;
const DDPF_FOURCC: u32 = 0x4;
const DDPF_RGB: u32 = 0x40;
const DDPF_LUMINANCE: u32 = 0x20000;

/// Pixel layout of a DDS surface.
#[derive(Clone, Copy)]
enum DdsFormat {
    Bc1,
    Bc2,
    Bc3,
    /// Uncompressed, `bytes` per pixel, channel masks R, G, B, A (A may be 0).
    Masked {
        bytes: usize,
        masks: [u32; 4],
        luminance: bool,
    },
}

const DDSD_MIPMAPCOUNT: u32 = 0x20000;

fn le32(b: &[u8], off: usize) -> Result<u32, String> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "dds: truncated header".to_string())
}

fn parse_dds_header(bytes: &[u8]) -> Result<(u32, u32, u32, DdsFormat, usize), String> {
    // Offsets below are relative to the file start (header begins at 4).
    if le32(bytes, 4)? != 124 {
        return Err("dds: bad header size".into());
    }
    let flags = le32(bytes, 8)?;
    let height = le32(bytes, 12)?;
    let width = le32(bytes, 16)?;
    let raw_mips = le32(bytes, 28)?;
    let pf_flags = le32(bytes, 80)?;
    let four_cc = bytes.get(84..88).ok_or("dds: truncated header")?;
    let bit_count = le32(bytes, 88)?;
    let masks = [
        le32(bytes, 92)?,
        le32(bytes, 96)?,
        le32(bytes, 100)?,
        le32(bytes, 104)?,
    ];
    let mut data_off = 128;
    if width == 0 || height == 0 {
        return Err(format!("dds: invalid size {width}x{height}"));
    }

    let format = if pf_flags & DDPF_FOURCC != 0 {
        match four_cc {
            b"DXT1" => DdsFormat::Bc1,
            b"DXT2" | b"DXT3" => DdsFormat::Bc2,
            b"DXT4" | b"DXT5" => DdsFormat::Bc3,
            b"DX10" => {
                let dxgi = le32(bytes, 128).map_err(|_| "dds: truncated DX10 header")?;
                bytes.get(128..148).ok_or("dds: truncated DX10 header")?;
                data_off = 148;
                match dxgi {
                    71 | 72 => DdsFormat::Bc1,
                    74 | 75 => DdsFormat::Bc2,
                    77 | 78 => DdsFormat::Bc3,
                    // R8G8B8A8 UNORM(/SRGB)
                    28 | 29 => DdsFormat::Masked {
                        bytes: 4,
                        masks: [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000],
                        luminance: false,
                    },
                    // B8G8R8A8 UNORM(/SRGB), B8G8R8X8 UNORM(/SRGB)
                    87 | 91 | 88 | 93 => DdsFormat::Masked {
                        bytes: 4,
                        masks: [
                            0xFF_0000,
                            0xFF00,
                            0xFF,
                            if matches!(dxgi, 87 | 91) {
                                0xFF00_0000
                            } else {
                                0
                            },
                        ],
                        luminance: false,
                    },
                    other => return Err(format!("dds: unsupported DXGI format {other}")),
                }
            }
            other => {
                return Err(format!(
                    "dds: unsupported FourCC {:?}",
                    String::from_utf8_lossy(other)
                ));
            }
        }
    } else if pf_flags & (DDPF_RGB | DDPF_LUMINANCE) != 0 {
        if bit_count == 0 || bit_count > 32 || bit_count % 8 != 0 {
            return Err(format!("dds: unsupported bit count {bit_count}"));
        }
        let mut masks = masks;
        if pf_flags & DDPF_ALPHAPIXELS == 0 {
            masks[3] = 0;
        }
        DdsFormat::Masked {
            bytes: bit_count as usize / 8,
            masks,
            luminance: pf_flags & DDPF_RGB == 0,
        }
    } else {
        return Err(format!("dds: unsupported pixel format flags {pf_flags:#x}"));
    };

    let max_mips = 32 - width.max(height).leading_zeros();
    let mip_count = if flags & DDSD_MIPMAPCOUNT != 0 && raw_mips > 1 {
        raw_mips.min(max_mips)
    } else {
        1
    };
    Ok((width, height, mip_count, format, data_off))
}

fn dds_level_bytes(format: DdsFormat, w: usize, h: usize) -> Result<usize, String> {
    match format {
        DdsFormat::Bc1 => w
            .div_ceil(4)
            .checked_mul(h.div_ceil(4))
            .and_then(|n| n.checked_mul(8))
            .ok_or_else(|| "dds: image too large".to_string()),
        DdsFormat::Bc2 | DdsFormat::Bc3 => w
            .div_ceil(4)
            .checked_mul(h.div_ceil(4))
            .and_then(|n| n.checked_mul(16))
            .ok_or_else(|| "dds: image too large".to_string()),
        DdsFormat::Masked { bytes: bpp, .. } => w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(bpp))
            .ok_or_else(|| "dds: image too large".to_string()),
    }
}

fn decode_dds_level(format: DdsFormat, data: &[u8], w: usize, h: usize) -> Result<Vec<u8>, String> {
    match format {
        DdsFormat::Bc1 => decode_bc(data, w, h, 8, |b, out| decode_bc1_color(b, out, true)),
        DdsFormat::Bc2 => decode_bc(data, w, h, 16, |b, out| {
            decode_bc1_color(&b[8..], out, false);
            let bits = u64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8]));
            for (i, px) in out.iter_mut().enumerate() {
                px[3] = ((bits >> (4 * i)) & 0xF) as u8 * 17;
            }
        }),
        DdsFormat::Bc3 => decode_bc(data, w, h, 16, |b, out| {
            decode_bc1_color(&b[8..], out, false);
            decode_bc3_alpha(&b[..8], out);
        }),
        DdsFormat::Masked {
            bytes: bpp,
            masks,
            luminance,
        } => decode_masked(data, w, h, bpp, masks, luminance),
    }
}

/// Parses the `DDS ` magic, 124-byte header and optional DX10 header, then
/// decodes the first mip level.
fn decode_dds(bytes: &[u8]) -> Result<Rgba, String> {
    let (width, height, _, format, data_off) = parse_dds_header(bytes)?;
    let data = &bytes[data_off.min(bytes.len())..];
    decode_dds_level(format, data, width as usize, height as usize).map(|pixels| Rgba {
        width,
        height,
        pixels,
    })
}

/// Decodes all pre-authored mip levels present in a DDS file (top level first).
pub fn decode_dds_mips(bytes: &[u8]) -> Result<Vec<Rgba>, String> {
    if !bytes.starts_with(b"DDS ") {
        return Err("dds: missing magic".into());
    }
    let (mut w, mut h, mip_count, format, mut off) = parse_dds_header(bytes)?;
    let mut out = Vec::with_capacity(mip_count as usize);
    for level in 0..mip_count {
        let need = dds_level_bytes(format, w as usize, h as usize)?;
        let Some(slice) = bytes.get(off..off + need) else {
            if level > 0 {
                break;
            }
            return Err(format!(
                "dds: truncated pixel data ({} of {need} bytes)",
                bytes.len().saturating_sub(off)
            ));
        };
        let pixels = decode_dds_level(format, slice, w as usize, h as usize)?;
        out.push(Rgba {
            width: w,
            height: h,
            pixels,
        });
        off += need;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    Ok(out)
}

/// Decodes a block-compressed image: `block_bytes` per 4x4 block, rows of
/// blocks top to bottom. Edge blocks are clipped to the image size.
fn decode_bc(
    data: &[u8],
    w: usize,
    h: usize,
    block_bytes: usize,
    block: impl Fn(&[u8], &mut [[u8; 4]; 16]),
) -> Result<Vec<u8>, String> {
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let need = bw
        .checked_mul(bh)
        .and_then(|n| n.checked_mul(block_bytes))
        .ok_or("dds: image too large")?;
    if data.len() < need {
        return Err(format!(
            "dds: truncated pixel data ({} of {need} bytes)",
            data.len()
        ));
    }
    let mut out = vec![0u8; w * h * 4];
    let mut texels = [[0u8; 4]; 16];
    for (bi, src) in data[..need].chunks_exact(block_bytes).enumerate() {
        let (bx, by) = (bi % bw * 4, bi / bw * 4);
        block(src, &mut texels);
        for py in 0..4.min(h - by) {
            for px in 0..4.min(w - bx) {
                let o = ((by + py) * w + bx + px) * 4;
                out[o..o + 4].copy_from_slice(&texels[py * 4 + px]);
            }
        }
    }
    Ok(out)
}

/// Expands RGB565 to RGB888.
fn rgb565(c: u16) -> [u8; 3] {
    let (r, g, b) = ((c >> 11) & 31, (c >> 5) & 63, c & 31);
    [
        ((r << 3) | (r >> 2)) as u8,
        ((g << 2) | (g >> 4)) as u8,
        ((b << 3) | (b >> 2)) as u8,
    ]
}

/// Decodes an 8-byte BC1 colour block. With `allow_alpha` (plain BC1) and
/// `c0 <= c1`, index 3 is transparent black; BC2/BC3 always use 4 colours.
fn decode_bc1_color(b: &[u8], out: &mut [[u8; 4]; 16], allow_alpha: bool) {
    let c0 = u16::from_le_bytes([b[0], b[1]]);
    let c1 = u16::from_le_bytes([b[2], b[3]]);
    let (p0, p1) = (rgb565(c0), rgb565(c1));
    let mix = |a: u8, b: u8, wa: u16, wb: u16| ((a as u16 * wa + b as u16 * wb) / (wa + wb)) as u8;
    let mut pal = [
        [p0[0], p0[1], p0[2], 255],
        [p1[0], p1[1], p1[2], 255],
        [0; 4],
        [0; 4],
    ];
    if c0 > c1 || !allow_alpha {
        for k in 0..3 {
            pal[2][k] = mix(p0[k], p1[k], 2, 1);
            pal[3][k] = mix(p0[k], p1[k], 1, 2);
        }
        pal[2][3] = 255;
        pal[3][3] = 255;
    } else {
        for k in 0..3 {
            pal[2][k] = mix(p0[k], p1[k], 1, 1);
        }
        pal[2][3] = 255; // pal[3] stays transparent black
    }
    let idx = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    for (i, px) in out.iter_mut().enumerate() {
        *px = pal[((idx >> (2 * i)) & 3) as usize];
    }
}

/// Decodes an 8-byte BC3 alpha block into the alpha channel of `out`.
fn decode_bc3_alpha(b: &[u8], out: &mut [[u8; 4]; 16]) {
    let (a0, a1) = (b[0] as u16, b[1] as u16);
    let mut pal = [0u8; 8];
    pal[0] = a0 as u8;
    pal[1] = a1 as u8;
    if a0 > a1 {
        for i in 1..7u16 {
            pal[i as usize + 1] = (((7 - i) * a0 + i * a1) / 7) as u8;
        }
    } else {
        for i in 1..5u16 {
            pal[i as usize + 1] = (((5 - i) * a0 + i * a1) / 5) as u8;
        }
        pal[6] = 0;
        pal[7] = 255;
    }
    let mut bits = [0u8; 8];
    bits[..6].copy_from_slice(&b[2..8]);
    let bits = u64::from_le_bytes(bits);
    for (i, px) in out.iter_mut().enumerate() {
        px[3] = pal[((bits >> (3 * i)) & 7) as usize];
    }
}

/// Extracts a channel by mask and rescales it to 8 bits (`None` if no mask).
fn channel(px: u32, mask: u32) -> Option<u8> {
    if mask == 0 {
        return None;
    }
    let shift = mask.trailing_zeros();
    let max = (mask >> shift) as u64;
    let v = ((px & mask) >> shift) as u64;
    Some(((v * 255 + max / 2) / max) as u8)
}

/// Decodes tightly packed uncompressed pixels using the format's bit masks.
fn decode_masked(
    data: &[u8],
    w: usize,
    h: usize,
    bpp: usize,
    masks: [u32; 4],
    luminance: bool,
) -> Result<Vec<u8>, String> {
    let need = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(bpp))
        .ok_or("dds: image too large")?;
    if data.len() < need {
        return Err(format!(
            "dds: truncated pixel data ({} of {need} bytes)",
            data.len()
        ));
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for src in data[..need].chunks_exact(bpp) {
        let mut word = [0u8; 4];
        word[..bpp].copy_from_slice(src);
        let px = u32::from_le_bytes(word);
        let r = channel(px, masks[0]).unwrap_or(0);
        let (g, b) = if luminance {
            (r, r)
        } else {
            (
                channel(px, masks[1]).unwrap_or(0),
                channel(px, masks[2]).unwrap_or(0),
            )
        };
        out.extend_from_slice(&[r, g, b, channel(px, masks[3]).unwrap_or(255)]);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a DDS file: header with the given pixel format, then `data`.
    fn dds(
        w: u32,
        h: u32,
        pf_flags: u32,
        four_cc: &[u8; 4],
        bits: u32,
        masks: [u32; 4],
        data: &[u8],
    ) -> Vec<u8> {
        let mut v = b"DDS ".to_vec();
        let mut hdr = [0u32; 31];
        hdr[0] = 124;
        hdr[1] = 0x1007; // CAPS | HEIGHT | WIDTH | PIXELFORMAT
        hdr[2] = h;
        hdr[3] = w;
        hdr[18] = 32; // pixel format size
        hdr[19] = pf_flags;
        hdr[20] = u32::from_le_bytes(*four_cc);
        hdr[21] = bits;
        hdr[22..26].copy_from_slice(&masks);
        hdr[26] = 0x1000; // DDSCAPS_TEXTURE
        for x in hdr {
            v.extend_from_slice(&x.to_le_bytes());
        }
        assert_eq!(v.len(), 128);
        v.extend_from_slice(data);
        v
    }

    fn fourcc(w: u32, h: u32, cc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        dds(w, h, DDPF_FOURCC, cc, 0, [0; 4], data)
    }

    fn px(img: &Rgba, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * img.width + x) * 4) as usize;
        img.pixels[o..o + 4].try_into().unwrap()
    }

    /// BC1 block: red (c0) / blue (c1); row 0 uses index 0, row 1 index 1,
    /// row 2 index 2, row 3 index 3.
    fn bc1_block(c0: u16, c1: u16) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&c0.to_le_bytes());
        b.extend_from_slice(&c1.to_le_bytes());
        b.extend_from_slice(&[0b00000000, 0b01010101, 0b10101010, 0b11111111]);
        b
    }

    const RED: u16 = 0xF800;
    const BLUE: u16 = 0x001F;

    #[test]
    fn png_round_trip() {
        let mut img = image::RgbaImage::new(3, 2);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([x as u8 * 80, y as u8 * 200, 7, 255 - x as u8]);
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let out = decode(&png).unwrap();
        assert_eq!((out.width, out.height), (3, 2));
        assert_eq!(out.pixels, img.into_raw());
    }

    #[test]
    fn bc1_four_colour_block() {
        let out = decode(&fourcc(4, 4, b"DXT1", &bc1_block(RED, BLUE))).unwrap();
        assert_eq!(out.pixels.len(), 64);
        assert_eq!(px(&out, 0, 0), [255, 0, 0, 255]);
        assert_eq!(px(&out, 3, 1), [0, 0, 255, 255]);
        assert_eq!(px(&out, 1, 2), [170, 0, 85, 255]); // 2/3 red + 1/3 blue
        assert_eq!(px(&out, 2, 3), [85, 0, 170, 255]);
    }

    #[test]
    fn bc1_punch_through_alpha() {
        // c0 <= c1 selects 3-colour mode with transparent index 3.
        let out = decode(&fourcc(4, 4, b"DXT1", &bc1_block(BLUE, RED))).unwrap();
        assert_eq!(px(&out, 0, 0), [0, 0, 255, 255]);
        assert_eq!(px(&out, 0, 1), [255, 0, 0, 255]);
        assert_eq!(px(&out, 0, 2), [127, 0, 127, 255]);
        assert_eq!(px(&out, 0, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn bc1_non_multiple_of_four_and_dx10() {
        // 5x3 image = 2x1 blocks; second block is solid blue.
        let mut data = bc1_block(RED, BLUE);
        data.extend(bc1_block(BLUE, RED).iter().take(4));
        data.extend([0; 4]);
        let mut file = fourcc(5, 3, b"DX10", &[]);
        for x in [71u32, 3, 0, 1, 0] {
            file.extend_from_slice(&x.to_le_bytes());
        }
        file.extend_from_slice(&data);
        let out = decode(&file).unwrap();
        assert_eq!((out.width, out.height, out.pixels.len()), (5, 3, 60));
        assert_eq!(px(&out, 3, 0), [255, 0, 0, 255]);
        assert_eq!(px(&out, 4, 0), [0, 0, 255, 255]);
        assert_eq!(px(&out, 0, 2), [170, 0, 85, 255]);
        assert_eq!(px(&out, 4, 2), [0, 0, 255, 255]);
    }

    #[test]
    fn bc3_alpha_block() {
        // Alpha endpoints 255 / 0 (8-value mode); pixel i uses index i % 8.
        let mut bits = 0u64;
        for i in 0..16 {
            bits |= ((i % 8) as u64) << (3 * i);
        }
        let mut block = vec![255, 0];
        block.extend_from_slice(&bits.to_le_bytes()[..6]);
        block.extend(bc1_block(BLUE, RED)); // BC3 colour is always 4-colour mode
        let out = decode(&fourcc(4, 4, b"DXT5", &block)).unwrap();
        let alphas: Vec<u8> = (0..16).map(|i| out.pixels[i * 4 + 3]).collect();
        let expect8 = [255, 0, 218, 182, 145, 109, 72, 36];
        assert_eq!(&alphas[..8], &expect8);
        assert_eq!(&alphas[8..], &expect8);
        // c0 < c1 would mean punch-through in BC1, but BC3 keeps 4 colours.
        assert_eq!(&out.pixels[48..51], &[170, 0, 85]);

        // 6-value mode: a0 <= a1, indices 6 and 7 are 0 and 255.
        block[0] = 0;
        block[1] = 100;
        let out = decode(&fourcc(4, 4, b"DXT5", &block)).unwrap();
        let alphas: Vec<u8> = (0..8).map(|i| out.pixels[i * 4 + 3]).collect();
        assert_eq!(alphas, [0, 100, 20, 40, 60, 80, 0, 255]);
    }

    #[test]
    fn bc2_explicit_alpha() {
        let mut block = 0xFEDC_BA98_7654_3210u64.to_le_bytes().to_vec();
        block.extend(bc1_block(RED, BLUE));
        let out = decode(&fourcc(4, 4, b"DXT3", &block)).unwrap();
        for i in 0..16 {
            assert_eq!(out.pixels[i * 4 + 3], i as u8 * 17);
        }
        assert_eq!(&out.pixels[..3], &[255, 0, 0]);
    }

    #[test]
    fn uncompressed_bgra_and_rgb() {
        let masks = [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000];
        let data = [10, 20, 30, 40, 50, 60, 70, 80]; // B G R A per pixel
        let out = decode(&dds(
            2,
            1,
            DDPF_RGB | DDPF_ALPHAPIXELS,
            b"\0\0\0\0",
            32,
            masks,
            &data,
        ))
        .unwrap();
        assert_eq!(out.pixels, [30, 20, 10, 40, 70, 60, 50, 80]);
        // Same data without ALPHAPIXELS: alpha forced opaque.
        let out = decode(&dds(2, 1, DDPF_RGB, b"\0\0\0\0", 32, masks, &data)).unwrap();
        assert_eq!(out.pixels, [30, 20, 10, 255, 70, 60, 50, 255]);
        // RGBA byte order.
        let rgba = [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000];
        let out = decode(&dds(
            2,
            1,
            DDPF_RGB | DDPF_ALPHAPIXELS,
            b"\0\0\0\0",
            32,
            rgba,
            &data,
        ))
        .unwrap();
        assert_eq!(out.pixels, data);
    }

    #[test]
    fn truncated_dds_errors() {
        let full = fourcc(8, 8, b"DXT5", &[0; 64]);
        assert!(decode(&full).is_ok());
        for len in 0..full.len() {
            assert!(decode(&full[..len]).is_err(), "prefix {len} decoded");
        }
        let masks = [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000];
        assert!(decode(&dds(2, 2, DDPF_RGB, b"\0\0\0\0", 32, masks, &[0; 15])).is_err());
        assert!(decode(&fourcc(0, 4, b"DXT1", &[0; 8])).is_err());
        assert!(decode(&fourcc(u32::MAX, u32::MAX, b"DXT1", &[0; 8])).is_err());
        assert!(decode(&fourcc(4, 4, b"ATI2", &[0; 16])).is_err());
    }

    #[test]
    fn garbage_errors() {
        assert!(decode(b"").is_err());
        assert!(decode(b"GIF89a....").unwrap_err().contains("unrecognised"));
        assert!(decode(b"\x89PNG\r\n\x1a\nnot really").is_err());
        assert!(decode(&[0xFF, 0xD8, 0xFF, 0x00, 1, 2, 3]).is_err());
        let mut seed = 0x9E37_79B9u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..2000 {
            let len = 128 + (rnd() % 64) as usize;
            let mut data: Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
            data[..8].copy_from_slice(b"DDS |\0\0\0");
            data[80] = [0x4, 0x40, 0x41, 0][(rnd() % 4) as usize];
            data[84..88]
                .copy_from_slice([b"DXT1", b"DXT5", b"DX10", b"DXT3"][(rnd() % 4) as usize]);
            data[12] %= 16;
            data[16] %= 16;
            for b in [13, 14, 15, 17, 18, 19] {
                data[b] = 0;
            }
            let _ = decode(&data);
        }
    }

    #[test]
    fn decode_dds_mips_reads_all_preauthored_levels() {
        // 8x8 -> 4x4 -> 2x2 -> 1x1 DXT1 with distinct solid RGB565 colors per mip:
        // mip 0 = red (0xF800), mip 1 = green (0x07E0), mip 2 = blue (0x001F), mip 3 = grey (0x8410).
        let solid_bc1 = |rgb565: u16| -> [u8; 8] {
            let c = rgb565.to_le_bytes();
            [c[0], c[1], c[0], c[1], 0, 0, 0, 0]
        };
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&solid_bc1(0xF800)); // 8x8 = 2x2 blocks
        }
        data.extend_from_slice(&solid_bc1(0x07E0)); // 4x4 = 1x1 block
        data.extend_from_slice(&solid_bc1(0x001F)); // 2x2 = 1x1 block
        data.extend_from_slice(&solid_bc1(0x8410)); // 1x1 = 1x1 block

        let mut bytes = fourcc(8, 8, b"DXT1", &data);
        // Set DDSD_MIPMAPCOUNT flag (offset 8) and dwMipMapCount = 4 (offset 28).
        let flags = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) | DDSD_MIPMAPCOUNT;
        bytes[8..12].copy_from_slice(&flags.to_le_bytes());
        bytes[28..32].copy_from_slice(&4u32.to_le_bytes());

        let mips = decode_dds_mips(&bytes).expect("decode_dds_mips");
        assert_eq!(mips.len(), 4);
        assert_eq!((mips[0].width, mips[0].height), (8, 8));
        assert_eq!((mips[1].width, mips[1].height), (4, 4));
        assert_eq!((mips[2].width, mips[2].height), (2, 2));
        assert_eq!((mips[3].width, mips[3].height), (1, 1));
        // Pre-authored mip colors are preserved verbatim (not regenerated from mip 0).
        assert_eq!(&mips[0].pixels[..3], &[255, 0, 0]);
        assert_eq!(&mips[1].pixels[..3], &[0, 255, 0]);
        assert_eq!(&mips[2].pixels[..3], &[0, 0, 255]);
        assert!(mips[3].pixels[0] >= 120 && mips[3].pixels[0] <= 140);
    }

    #[test]
    fn decodes_bmp_and_tga() {
        let src = image::RgbaImage::from_fn(2, 2, |x, y| {
            image::Rgba([(x * 100 + 20) as u8, (y * 100 + 40) as u8, 200, 255])
        });
        let dyn_img = image::DynamicImage::ImageRgba8(src.clone());
        let mut bmp = Vec::new();
        dyn_img.write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp).unwrap();
        assert!(is_bmp(&bmp));
        assert!(is_supported_image(&bmp));
        let dec_bmp = decode(&bmp).unwrap();
        assert_eq!((dec_bmp.width, dec_bmp.height), (2, 2));
        assert_eq!(&dec_bmp.pixels[..4], &[20, 40, 200, 255]);

        let mut tga = Vec::new();
        dyn_img.write_to(&mut std::io::Cursor::new(&mut tga), image::ImageFormat::Tga).unwrap();
        assert!(is_tga(&tga));
        assert!(is_supported_image(&tga));
        let dec_tga = decode(&tga).unwrap();
        assert_eq!((dec_tga.width, dec_tga.height), (2, 2));
        assert_eq!(dec_tga.pixels, src.into_raw());

        // Non-image headers must not be misidentified as BMP or TGA.
        assert!(!is_supported_image(b"<roblox!binary>"));
        assert!(!is_supported_image(b"<roblox version=\"4\"></roblox>"));
        assert!(!is_supported_image(b"not an image"));
    }
}


/// Decodes textures on a few worker threads (a map load asks for hundreds at
/// once; decoding them in the frame that asked froze it for seconds).
/// A decoded image and its mip chain (`mip_chain`), both made on a
/// decode worker so the upload on the main thread only copies.
pub type Decoded = Result<(Rgba, Option<Vec<u8>>, Option<Waiting>), String>;

/// Bytes decoded by the workers and not uploaded yet. The workers pause
/// above WAITING_LIMIT: they decode faster than frames upload, and a map
/// load's hundreds of images (each with its mip chain, ~10 MB at 1024²)
/// otherwise all sat in memory at once.
static WAITING_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const WAITING_LIMIT: usize = if cfg!(any(target_os = "ios", target_os = "android")) { 16 << 20 } else { 192 << 20 };

/// A decoded image's share of WAITING_BYTES, given back when it is dropped
/// (uploaded, or its cache gone).
pub struct Waiting(usize);

impl Waiting {
    fn new(bytes: usize) -> Self {
        WAITING_BYTES.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Waiting(bytes)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING_BYTES.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn decode_async(bytes: std::sync::Arc<Vec<u8>>, done: std::sync::mpsc::Sender<(String, Decoded)>, id: String) {
    #[cfg(target_arch = "wasm32")]
    {
        use std::cell::RefCell;
        use std::collections::VecDeque;
        type Job = (std::sync::Arc<Vec<u8>>, std::sync::mpsc::Sender<(String, Decoded)>, String);
        thread_local! {
            static QUEUE: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
            static RUNNING: RefCell<bool> = const { RefCell::new(false) };
        }
        QUEUE.with(|q| q.borrow_mut().push_back((bytes, done, id)));
        let should_start = RUNNING.with(|r| {
            let mut b = r.borrow_mut();
            if *b {
                false
            } else {
                *b = true;
                true
            }
        });
        if should_start {
            wasm_bindgen_futures::spawn_local(async {
                let mobile = crate::rustudio_settings::mobile_ui();
                let budget_ms: u128 = if mobile { 4 } else { 5 };
                let yield_ms: u32 = if mobile { 16 } else { 16 };
                let mut batch_start = crate::time::Instant::now();
                let mut batch_count = 0usize;
                loop {
                    let limit = if mobile { 4 * 1024 * 1024 } else { WAITING_LIMIT };
                    if WAITING_BYTES.load(std::sync::atomic::Ordering::Relaxed) > limit {
                        rustudio_account::web::web_http::sleep_ms(32).await;
                        batch_start = crate::time::Instant::now();
                        batch_count = 0;
                        continue;
                    }
                    let job = QUEUE.with(|q| q.borrow_mut().pop_front());
                    let Some((bytes, done, id)) = job else {
                        RUNNING.with(|r| *r.borrow_mut() = false);
                        return;
                    };
                    let mut large = false;
                    let r = decode(&bytes).map(|img| {
                        large = img.width.max(img.height) > 256;
                        let mips = mip_chain_for(&img);
                        let waiting = Waiting::new(img.pixels.len() + mips.as_ref().map_or(0, |m| m.len()));
                        (img, mips, Some(waiting))
                    });
                    let _ = done.send((id, r));
                    batch_count += 1;
                    // Time-budget decodes (~4-6ms per slice) so small icons/decals
                    // decode quickly while large textures still yield cleanly each frame.
                    if large || batch_count >= 8 || batch_start.elapsed().as_millis() >= budget_ms {
                        rustudio_account::web::web_http::sleep_ms(yield_ms).await;
                        batch_start = crate::time::Instant::now();
                        batch_count = 0;
                    }
                }
            });
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    use std::sync::{mpsc, Mutex, OnceLock};
    type Job = (std::sync::Arc<Vec<u8>>, mpsc::Sender<(String, Decoded)>, String);
    static POOL: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        let n = if cfg!(any(target_os = "ios", target_os = "android")) {
            // Single async decode worker on iOS avoids multi-thread 4K image
            // spikes and extra libmalloc per-thread magazine arenas.
            1
        } else {
            (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8) / 2).max(1)
        };
        for i in 0..n {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name(format!("tex-decode-{i}")).spawn(move || loop {
                let job = rx.lock().ok().and_then(|r| r.recv().ok());
                let Some((bytes, done, id)) = job else { return };
                // (at most 15 s: images nothing asks for again, their parts
                // gone, must not stop the loading for good)
                let t0 = crate::time::Instant::now();
                while WAITING_BYTES.load(std::sync::atomic::Ordering::Relaxed) > WAITING_LIMIT && t0.elapsed().as_secs() < 15 {
                    std::thread::sleep(std::time::Duration::from_millis(4));
                }
                let _p = crate::profiler::scope("tex_decode", crate::profiler::Cat::Assets);
                let r = decode(&bytes).map(|img| {
                    let mips = mip_chain_for(&img);
                    let waiting = Waiting::new(img.pixels.len() + mips.as_ref().map_or(0, |m| m.len()));
                    (img, mips, Some(waiting))
                });
                let _ = done.send((id, r));
            });
        }
        Mutex::new(tx)
    });
    if let Ok(tx) = pool.lock() {
        let _ = tx.send((bytes, done, id));
    }
    }
}

thread_local! {
    /// Mips made off the main thread for the image being uploaded (its
    /// pixels' address and the chain): see [`with_mips`].
    static READY_MIPS: std::cell::RefCell<Option<(usize, Vec<u8>)>> = const { std::cell::RefCell::new(None) };
}

/// The mip chain add_texture would make for `img` (None when it makes none).
pub fn mip_chain_for(img: &Rgba) -> Option<Vec<u8>> {
    let (w, h) = (img.width.max(1), img.height.max(1));
    (img.pixels.len() == (w * h * 4) as usize).then(|| mip_chain(w, h, &img.pixels))
}

/// An RGBA8 data image (normal / roughness / metalness: no sRGB) followed
/// by its mip levels, 2×2 texels averaged as stored.
pub fn data_mip_chain(mut w: u32, mut h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    let mut prev = rgba.to_vec();
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0; (nw * nh * 4) as usize];
        for y in 0..nh { for x in 0..nw { for c in 0..4 {
            let mut sum = 0u16;
            for (dx, dy) in [(0,0), (1,0), (0,1), (1,1)] {
                sum += prev[(((y*2+dy).min(h-1)*w + (x*2+dx).min(w-1))*4) as usize + c] as u16;
            }
            next[((y*nw+x)*4) as usize+c] = ((sum+2)/4) as u8;
        }}}
        out.extend_from_slice(&next);
        prev = next;
        w = nw; h = nh;
    }
    out
}

/// Runs `upload` (which adds `pixels` as a texture) with `mips` already made
/// for it: add_texture takes them instead of building the chain itself.
pub fn with_mips<R>(pixels: &[u8], mips: Option<Vec<u8>>, upload: impl FnOnce() -> R) -> R {
    let Some(m) = mips else { return upload() };
    READY_MIPS.with(|c| *c.borrow_mut() = Some((pixels.as_ptr() as usize, m)));
    let r = upload();
    READY_MIPS.with(|c| c.borrow_mut().take());
    r
}

/// The chain `with_mips` made for these pixels, for the upload running now.
pub fn ready_mips(rgba: &[u8]) -> Option<Vec<u8>> {
    READY_MIPS.with(|c| {
        let mut c = c.borrow_mut();
        match c.as_ref() {
            Some((p, _)) if *p == rgba.as_ptr() as usize => c.take().map(|m| m.1),
            _ => None,
        }
    })
}

/// An RGBA8 sRGB image followed by its mip levels, 2×2 texels averaged in
/// linear light (see `add_texture`).
pub fn mip_chain(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    use std::sync::OnceLock;
    static TO_LIN: OnceLock<[f32; 256]> = OnceLock::new();
    let to_lin = TO_LIN.get_or_init(|| std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2)));
    // round(v^(1/2.2) * 255) without powf: the byte whose rounding interval
    // holds v (thresholds ((s - 0.5) / 255)^2.2). powf per channel per texel
    // made mip chains a large share of a map load's texture time.
    static TH: OnceLock<[f32; 255]> = OnceLock::new();
    let th = TH.get_or_init(|| std::array::from_fn(|i| ((i as f32 + 0.5) / 255.0).powf(2.2)));
    let to_srgb = |v: f32| th.partition_point(|&t| t <= v) as u8;
    // (exactly the chain's size: growing a Vec of level 0 by doubling held
    // half as much again as the chain needs)
    let mut total = rgba.len();
    let (mut cw, mut ch) = (w, h);
    while cw > 1 || ch > 1 {
        (cw, ch) = ((cw / 2).max(1), (ch / 2).max(1));
        total += (cw * ch * 4) as usize;
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(rgba);
    let (mut cw, mut ch) = (w, h);
    let mut prev = rgba.to_vec();
    while cw > 1 || ch > 1 {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                let mut acc = [0f32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(cw - 1);
                    let sy = (y * 2 + dy).min(ch - 1);
                    let o = ((sy * cw + sx) * 4) as usize;
                    for c in 0..3 {
                        acc[c] += to_lin[prev[o + c] as usize];
                    }
                    acc[3] += prev[o + 3] as f32;
                }
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..3 {
                    next[o + c] = to_srgb(acc[c] * 0.25);
                }
                next[o + 3] = (acc[3] * 0.25 + 0.5) as u8;
            }
        }
        out.extend_from_slice(&next);
        prev = next;
        cw = nw;
        ch = nh;
    }
    out
}
