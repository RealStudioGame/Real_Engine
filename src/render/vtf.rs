//! Valve Texture Format (`.vtf`), decoded to RGBA8.
//!
//! A VTF is a header, a low-resolution preview, a chain of mips stored
//! smallest-first, then the frames of the top mip. That order is the only
//! genuinely awkward part of the format; the pixels themselves are either
//! uncompressed or S3TC (the same DXT blocks a `.dds` uses).
//!
//! The engine only needs the top mip of frame zero here. It resizes that to the
//! fixed material size and uploads it into the same texture arrays the
//! procedural surfaces live in, so a map's own art and the fallback palette are
//! indistinguishable to the shader.
//!
//! # What is supported
//!
//! | format | decoding |
//! |--------|----------|
//! | DXT1 / DXT1 with alpha | RGB, one-bit transparency |
//! | DXT3 | explicit 4-bit alpha |
//! | DXT5 | interpolated 8-bit alpha |
//! | RGB888, BGR888 | 24-bit colour |
//! | RGBA8888, BGRA8888, BGRX8888 | 32-bit colour |
//! | A8, IA88 | alpha / luminance-alpha |
//!
//! Everything else is refused by name rather than guessed at. A texture the
//! engine cannot read becomes the procedural surface for its slot, which looks
//! intentional; guessing at a format would look like corruption.

/// One decoded image, top-left origin, four bytes per pixel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    /// `RGBA8`, row-major, no padding.
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn new(width: usize, height: usize, rgba: Vec<u8>) -> Self {
        Image { width, height, rgba }
    }

    /// Resize with a box filter into a square `size * size` image.
    ///
    /// Box rather than bilinear because the destination is smaller than almost
    /// every real texture: averaging the source footprint is what keeps a
    /// brick pattern from aliasing into noise when a 1024-wide wall becomes a
    /// 256-wide array slice.
    pub fn resize_square(&self, size: usize) -> Image {
        if self.width == 0 || self.height == 0 || size == 0 {
            return Image::default();
        }
        if self.width == size && self.height == size {
            return self.clone();
        }
        let mut rgba = vec![0u8; size * size * 4];
        for y in 0..size {
            let y0 = y * self.height / size;
            let y1 = ((y + 1) * self.height / size).max(y0 + 1).min(self.height);
            for x in 0..size {
                let x0 = x * self.width / size;
                let x1 = ((x + 1) * self.width / size).max(x0 + 1).min(self.width);
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let at = (sy * self.width + sx) * 4;
                        for channel in 0..4 {
                            sum[channel] += self.rgba[at + channel] as u32;
                        }
                        count += 1;
                    }
                }
                let out = (y * size + x) * 4;
                let count = count.max(1);
                for channel in 0..4 {
                    rgba[out + channel] = (sum[channel] / count) as u8;
                }
            }
        }
        Image::new(size, size, rgba)
    }

    /// Luminance of one texel, 0..1, for deriving a normal map from real art.
    pub fn luminance(&self, x: usize, y: usize) -> f32 {
        if self.width == 0 || self.height == 0 {
            return 0.5;
        }
        let x = x.min(self.width - 1);
        let y = y.min(self.height - 1);
        let at = (y * self.width + x) * 4;
        let r = self.rgba[at] as f32 / 255.0;
        let g = self.rgba[at + 1] as f32 / 255.0;
        let b = self.rgba[at + 2] as f32 / 255.0;
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }
}

/// Why a `.vtf` could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VtfError {
    TooShort { needed: usize, had: usize },
    BadMagic,
    ZeroSize,
    UnsupportedFormat { format: u32 },
    TruncatedMip { needed: usize, had: usize },
}

impl std::fmt::Display for VtfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VtfError::TooShort { needed, had } => {
                write!(f, ".vtf is too short: needed {needed} bytes, had {had}")
            }
            VtfError::BadMagic => write!(f, "not a .vtf file"),
            VtfError::ZeroSize => write!(f, ".vtf has a zero dimension"),
            VtfError::UnsupportedFormat { format } => {
                write!(f, ".vtf uses unsupported image format {format}")
            }
            VtfError::TruncatedMip { needed, had } => {
                write!(f, ".vtf ends before its top mip: needed {needed} bytes, had {had}")
            }
        }
    }
}

impl std::error::Error for VtfError {}

/// Read the top mip of frame zero.
pub fn read(bytes: &[u8]) -> Result<Image, VtfError> {
    const HEADER: usize = 80;
    if bytes.len() < HEADER {
        return Err(VtfError::TooShort {
            needed: HEADER,
            had: bytes.len(),
        });
    }
    if bytes.get(..3) != Some(b"VTF") {
        return Err(VtfError::BadMagic);
    }
    let header_size = u32_at(bytes, 12).unwrap_or(HEADER as u32) as usize;
    let width = u16_at(bytes, 16).unwrap_or(0) as usize;
    let height = u16_at(bytes, 18).unwrap_or(0) as usize;
    if width == 0 || height == 0 {
        return Err(VtfError::ZeroSize);
    }
    let frames = (u16_at(bytes, 24).unwrap_or(1) as usize).max(1);
    let image_format = u32_at(bytes, 52).unwrap_or(u32::MAX);
    let mip_count = (*bytes.get(56).unwrap_or(&1) as usize).clamp(1, 16);
    let low_format = u32_at(bytes, 57).unwrap_or(u32::MAX);
    let low_width = *bytes.get(61).unwrap_or(&0) as usize;
    let low_height = *bytes.get(62).unwrap_or(&0) as usize;
    let num_resources = u32_at(bytes, 68).unwrap_or(0) as usize;

    let block = format_block(image_format)?;

    // Version 7.3 and later point at the image data with a resource table.
    // Older files put it directly after the low-resolution preview.
    let mut data_offset = if header_size >= 64 && header_size <= bytes.len() {
        header_size
    } else {
        HEADER
    };
    let mut used_resource = false;
    if num_resources > 0 && num_resources < 64 {
        let table_end = HEADER + num_resources * 8;
        if table_end <= bytes.len() {
            for index in 0..num_resources {
                let at = HEADER + index * 8;
                let tag = *bytes.get(at).unwrap_or(&0);
                if tag == 0x30 {
                    if let Some(offset) = u32_at(bytes, at + 4) {
                        data_offset = offset as usize;
                        used_resource = true;
                        break;
                    }
                }
            }
        }
    }
    if !used_resource && low_format != u32::MAX && low_width > 0 && low_height > 0 {
        if let Some(low) = format_block(low_format).ok() {
            data_offset = data_offset.saturating_add(mip_size(low_width, low_height, low));
        }
    }

    // Mips are stored smallest first, and every mip repeats for each frame.
    for mip in (1..mip_count).rev() {
        let mip_w = (width >> mip).max(1);
        let mip_h = (height >> mip).max(1);
        data_offset = data_offset.saturating_add(mip_size(mip_w, mip_h, block) * frames);
    }

    let needed = mip_size(width, height, block);
    if data_offset.saturating_add(needed) > bytes.len() {
        return Err(VtfError::TruncatedMip {
            needed: data_offset + needed,
            had: bytes.len(),
        });
    }
    let data = &bytes[data_offset..data_offset + needed];
    let rgba = decode(width, height, block, data)?;
    Ok(Image::new(width, height, rgba))
}

/// Data needed for one mip level of one frame.
fn mip_size(width: usize, height: usize, block: BlockFormat) -> usize {
    match block {
        BlockFormat::Dxt1 | BlockFormat::Dxt1Alpha => {
            width.div_ceil(4) * height.div_ceil(4) * 8
        }
        BlockFormat::Dxt3 | BlockFormat::Dxt5 => {
            width.div_ceil(4) * height.div_ceil(4) * 16
        }
        BlockFormat::Uncompressed { bytes, .. } => {
            width.saturating_mul(height).saturating_mul(bytes)
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockFormat {
    Dxt1,
    Dxt1Alpha,
    Dxt3,
    Dxt5,
    /// Bytes per pixel and the order the channels are stored in.
    Uncompressed { bytes: usize, order: ChannelOrder },
}

/// Channel order of an uncompressed VTF texel.
///
/// Source has four 32-bit layouts and they are not all "RGB with a leading
/// alpha": `ARGB` starts with alpha, `ABGR` is reversed, and reading either as
/// plain RGBA swaps red and blue on every loaded wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelOrder {
    Rgba,
    Bgra,
    Argb,
    Abgr,
    Rgb,
    Bgr,
}

fn format_block(format: u32) -> Result<BlockFormat, VtfError> {
    match format {
        13 => Ok(BlockFormat::Dxt1),
        20 => Ok(BlockFormat::Dxt1Alpha),
        14 => Ok(BlockFormat::Dxt3),
        15 => Ok(BlockFormat::Dxt5),
        0 => Ok(BlockFormat::Uncompressed { bytes: 4, order: ChannelOrder::Rgba }),
        1 => Ok(BlockFormat::Uncompressed { bytes: 4, order: ChannelOrder::Abgr }),
        11 => Ok(BlockFormat::Uncompressed { bytes: 4, order: ChannelOrder::Argb }),
        12 | 16 => Ok(BlockFormat::Uncompressed { bytes: 4, order: ChannelOrder::Bgra }),
        2 | 9 => Ok(BlockFormat::Uncompressed { bytes: 3, order: ChannelOrder::Rgb }),
        3 | 10 => Ok(BlockFormat::Uncompressed { bytes: 3, order: ChannelOrder::Bgr }),
        6 => Ok(BlockFormat::Uncompressed { bytes: 2, order: ChannelOrder::Rgba }),
        8 => Ok(BlockFormat::Uncompressed { bytes: 1, order: ChannelOrder::Rgba }),
        other => Err(VtfError::UnsupportedFormat { format: other }),
    }
}

fn decode(
    width: usize,
    height: usize,
    format: BlockFormat,
    data: &[u8],
) -> Result<Vec<u8>, VtfError> {
    match format {
        BlockFormat::Dxt1 | BlockFormat::Dxt1Alpha | BlockFormat::Dxt3 | BlockFormat::Dxt5 => {
            Ok(decode_s3tc(width, height, format, data)?)
        }
        BlockFormat::Uncompressed { bytes, order } => {
            let needed = width * height * bytes;
            if data.len() < needed {
                return Err(VtfError::TruncatedMip {
                    needed,
                    had: data.len(),
                });
            }
            let mut out = vec![0u8; width * height * 4];
            for pixel in 0..width * height {
                let at = pixel * bytes;
                let dst = pixel * 4;
                let (r, g, b, a) = match bytes {
                    4 => {
                        let value = &data[at..at + 4];
                        match order {
                            ChannelOrder::Rgba => (value[0], value[1], value[2], value[3]),
                            ChannelOrder::Bgra => (value[2], value[1], value[0], value[3]),
                            ChannelOrder::Argb => (value[1], value[2], value[3], value[0]),
                            ChannelOrder::Abgr => (value[3], value[2], value[1], value[0]),
                            _ => (value[0], value[1], value[2], value[3]),
                        }
                    }
                    3 => {
                        if matches!(order, ChannelOrder::Bgr) {
                            (data[at + 2], data[at + 1], data[at], 255)
                        } else {
                            (data[at], data[at + 1], data[at + 2], 255)
                        }
                    }
                    2 => {
                        let l = data[at];
                        (l, l, l, data[at + 1])
                    }
                    _ => {
                        let a = data[at];
                        (a, a, a, a)
                    }
                };
                out[dst] = r;
                out[dst + 1] = g;
                out[dst + 2] = b;
                out[dst + 3] = a;
            }
            Ok(out)
        }
    }
}

/// Decode S3TC blocks into RGBA.
fn decode_s3tc(
    width: usize,
    height: usize,
    format: BlockFormat,
    data: &[u8],
) -> Result<Vec<u8>, VtfError> {
    let block_bytes = match format {
        BlockFormat::Dxt1 | BlockFormat::Dxt1Alpha => 8,
        _ => 16,
    };
    let blocks_x = width.div_ceil(4);
    let blocks_y = height.div_ceil(4);
    let needed = blocks_x * blocks_y * block_bytes;
    if data.len() < needed {
        return Err(VtfError::TruncatedMip {
            needed,
            had: data.len(),
        });
    }
    let mut out = vec![0u8; width * height * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let at = (by * blocks_x + bx) * block_bytes;
            let block = &data[at..at + block_bytes];
            let color = match format {
                BlockFormat::Dxt1 => &block[..8],
                BlockFormat::Dxt1Alpha => &block[..8],
                _ => &block[8..16],
            };
            let mut pixels = [0u8; 64];
            let four_color = !matches!(format, BlockFormat::Dxt1 | BlockFormat::Dxt1Alpha);
            decode_color_block(color, four_color, &mut pixels);
            if matches!(format, BlockFormat::Dxt3) {
                decode_alpha_dxt3(&block[..8], &mut pixels);
            } else if matches!(format, BlockFormat::Dxt5) {
                decode_alpha_dxt5(&block[..8], &mut pixels);
            } else if matches!(format, BlockFormat::Dxt1Alpha) {
                // DXT1_ONEBITALPHA means one palette entry is transparent
                // black; `decode_color_block` already wrote alpha 0 there.
            }
            for py in 0..4 {
                for px in 0..4 {
                    let x = bx * 4 + px;
                    let y = by * 4 + py;
                    if x >= width || y >= height {
                        continue;
                    }
                    let src = (py * 4 + px) * 4;
                    let dst = (y * width + x) * 4;
                    out[dst..dst + 4].copy_from_slice(&pixels[src..src + 4]);
                }
            }
        }
    }
    Ok(out)
}

fn decode_color_block(block: &[u8], four_color: bool, out: &mut [u8; 64]) {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let a = expand565(c0);
    let b = expand565(c1);
    let mut palette = [[0u8; 4]; 4];
    palette[0] = [a[0], a[1], a[2], 255];
    palette[1] = [b[0], b[1], b[2], 255];
    if c0 > c1 || four_color {
        palette[2] = [
            ((a[0] as u16 + b[0] as u16) / 2) as u8,
            ((a[1] as u16 + b[1] as u16) / 2) as u8,
            ((a[2] as u16 + b[2] as u16) / 2) as u8,
            255,
        ];
        palette[3] = [
            ((a[0] as u16 + 2 * b[0] as u16) / 3) as u8,
            ((a[1] as u16 + 2 * b[1] as u16) / 3) as u8,
            ((a[2] as u16 + 2 * b[2] as u16) / 3) as u8,
            255,
        ];
    } else {
        palette[2] = [
            ((a[0] as u16 + b[0] as u16) / 2) as u8,
            ((a[1] as u16 + b[1] as u16) / 2) as u8,
            ((a[2] as u16 + b[2] as u16) / 2) as u8,
            255,
        ];
        palette[3] = [0, 0, 0, 0];
    }
    let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    for pixel in 0..16 {
        let index = ((indices >> (pixel * 2)) & 0b11) as usize;
        out[pixel * 4..pixel * 4 + 4].copy_from_slice(&palette[index]);
    }
}

fn decode_alpha_dxt3(block: &[u8], out: &mut [u8; 64]) {
    for pixel in 0..16 {
        let byte = block[pixel / 2];
        let nibble = if pixel % 2 == 0 { byte & 0x0f } else { byte >> 4 };
        out[pixel * 4 + 3] = nibble * 17;
    }
}

fn decode_alpha_dxt5(block: &[u8], out: &mut [u8; 64]) {
    let a0 = block[0];
    let a1 = block[1];
    let mut palette = [0u8; 8];
    palette[0] = a0;
    palette[1] = a1;
    if a0 > a1 {
        for index in 2..8 {
            let n = index as u16 - 1;
            palette[index] = (((8 - n) * a0 as u16 + n * a1 as u16) / 7) as u8;
        }
    } else {
        for index in 2..6 {
            let n = index as u16 - 1;
            palette[index] = (((6 - n) * a0 as u16 + n * a1 as u16) / 5) as u8;
        }
        palette[6] = 0;
        palette[7] = 255;
    }
    let bits = u64::from_le_bytes([
        block[2], block[3], block[4], block[5], block[6], block[7], 0, 0,
    ]);
    for pixel in 0..16 {
        let index = ((bits >> (pixel * 3)) & 0b111) as usize;
        out[pixel * 4 + 3] = palette[index];
    }
}

fn expand565(value: u16) -> [u8; 3] {
    let r = ((value >> 11) & 0x1f) as u16;
    let g = ((value >> 5) & 0x3f) as u16;
    let b = (value & 0x1f) as u16;
    [
        (r * 255 / 31) as u8,
        (g * 255 / 63) as u8,
        (b * 255 / 31) as u8,
    ]
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *bytes.get(at)?,
        *bytes.get(at + 1)?,
        *bytes.get(at + 2)?,
        *bytes.get(at + 3)?,
    ]))
}

/// Read a `.vtf` from disk.
pub fn read_file(path: &std::path::Path) -> Result<Image, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    read(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dxt1_block_uses_its_two_colours() {
        // Red and blue endpoints, every index zero.
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&0xf800u16.to_le_bytes());
        block[2..4].copy_from_slice(&0x001fu16.to_le_bytes());
        let mut out = [0u8; 64];
        decode_color_block(&block, false, &mut out);
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn dxt5_alpha_interpolates_between_its_endpoints() {
        let mut block = [0u8; 16];
        block[0] = 255;
        block[1] = 0;
        // Pixel 0 uses index 1, pixel 1 uses index 0.
        block[2] = 0b001;
        let mut out = [0u8; 64];
        decode_alpha_dxt5(&block[..8], &mut out);
        assert_eq!(out[0 * 4 + 3], 0);
        assert_eq!(out[1 * 4 + 3], 255);
    }

    #[test]
    fn an_uncompressed_vtf_reads_its_top_mip() {
        let mut bytes = vec![0u8; 80 + 4 * 4 * 4];
        bytes[0..3].copy_from_slice(b"VTF");
        bytes[12..16].copy_from_slice(&80u32.to_le_bytes());
        bytes[16..18].copy_from_slice(&4u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&4u16.to_le_bytes());
        bytes[24..26].copy_from_slice(&1u16.to_le_bytes());
        bytes[52..56].copy_from_slice(&0u32.to_le_bytes()); // RGBA8888
        bytes[56] = 1;
        bytes[68..72].copy_from_slice(&0u32.to_le_bytes());
        for pixel in 0..16 {
            bytes[80 + pixel * 4] = 255;
            bytes[80 + pixel * 4 + 3] = 255;
        }
        let image = read(&bytes).expect("decodes");
        assert_eq!((image.width, image.height), (4, 4));
        assert_eq!(image.rgba[0], 255);
        assert_eq!(image.rgba[3], 255);
    }

    #[test]
    fn a_file_with_the_wrong_magic_is_refused() {
        let mut bytes = vec![0u8; 80];
        bytes[0..3].copy_from_slice(b"PNG");
        assert_eq!(read(&bytes), Err(VtfError::BadMagic));
    }

    #[test]
    fn resizing_averages_the_source_footprint() {
        let image = Image::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 0, 0, 255, // row 0
                0, 0, 0, 255, 255, 0, 0, 255, // row 1
            ],
        );
        let small = image.resize_square(1);
        assert_eq!(small.rgba, vec![127, 0, 0, 255]);
    }
}
