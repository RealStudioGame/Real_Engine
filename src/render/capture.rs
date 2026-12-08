//! Reading a rendered frame back and judging it by numbers.
//!
//! "The picture looks too dark" is not a bug report a renderer can be fixed against,
//! because "too dark" is a judgement and the numbers behind it are not visible. This
//! turns a frame into the numbers that judgement is made from: how bright it is overall,
//! how much of it is crushed to black, how much is clipped to white, and how much of the
//! image is one flat colour.
//!
//! Used by `examples/frame_stats.rs`, and by the tests that keep exposure and the ambient
//! level from drifting back to somewhere unreadable.

use crate::render::renderer::FrameImage;

/// The numbers that decide whether a frame is readable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameStats {
    /// Mean relative luminance, 0 black to 1 white.
    pub mean: f32,
    /// The 5th and 95th percentiles, which bracket what the picture is made of and ignore
    /// the few brightest pixels that a lamp makes inevitable.
    pub low: f32,
    pub high: f32,
    /// Fraction of pixels below `BLACK_FLOOR`: black with no detail left in it.
    pub crushed: f32,
    /// Fraction of pixels above `WHITE_CEILING`: clipped, so the detail there is gone.
    pub clipped: f32,
    /// Distinct colours after quantising each channel to 5 bits.
    ///
    /// A number that collapses under quantisation means the frame is a flat wash - the
    /// symptom of a fog or a bloom that has eaten the contrast, which a mean alone
    /// happily reports as "perfectly exposed".
    pub distinct: usize,
}

/// Below this, a pixel is black with nothing recoverable in it.
pub const BLACK_FLOOR: f32 = 0.004;

/// Above this, a pixel is clipped and its detail is gone.
pub const WHITE_CEILING: f32 = 0.996;

/// A frame that is this dark is not a dark scene, it is a scene nobody can see.
pub const DARKEST_ACCEPTABLE_MEAN: f32 = 0.02;

/// A frame brighter than this is blown out: the sky, or every surface.
pub const BRIGHTEST_ACCEPTABLE_MEAN: f32 = 0.55;

/// More clipped than this and the picture has lost its highlights.
pub const MAX_CLIPPED: f32 = 0.02;

/// Fewer distinct colours than this and the picture is a wash rather than a scene.
pub const MIN_DISTINCT: usize = 64;

/// Rec. 709 luminance weights, on gamma-encoded values: what the eye calls brightness is
/// closer to that than to a flat average, and green carrying most of it is the usual.
fn luma(r: u8, g: u8, b: u8) -> f32 {
    const R: f32 = 0.2126;
    const G: f32 = 0.7152;
    const B: f32 = 0.0722;
    let max = 255.0f32;
    R * r as f32 / max + G * g as f32 / max + B * b as f32 / max
}

impl FrameImage {
    /// The brightness and contrast numbers for one frame.
    ///
    /// `BGRA`, tightly packed, top-down - the order [`crate::render::renderer::RenderDevice::read_back_buffer`]
    /// returns.
    pub fn stats(&self) -> FrameStats {
        let mut lumas: Vec<f32> = Vec::with_capacity(self.pixels.len() / 4);
        let mut crushed = 0usize;
        let mut clipped = 0usize;
        let mut colours = std::collections::HashSet::new();

        for pixel in self.pixels.chunks_exact(4) {
            let (b, g, r, _) = (pixel[0], pixel[1], pixel[2], pixel[3]);
            let value = luma(r, g, b);
            lumas.push(value);
            if value <= BLACK_FLOOR {
                crushed += 1;
            }
            if value >= WHITE_CEILING {
                clipped += 1;
            }
            // 5 bits per channel: near enough to 32k colours that a real scene keeps
            // almost all of them, few enough that a flat wash is obvious.
            colours
                .insert(((r as usize >> 3) << 10) | ((g as usize >> 3) << 5) | (b as usize >> 3));
        }

        if lumas.is_empty() {
            return FrameStats {
                mean: 0.0,
                low: 0.0,
                high: 0.0,
                crushed: 0.0,
                clipped: 0.0,
                distinct: 0,
            };
        }

        let count = lumas.len() as f32;
        let mean = lumas.iter().sum::<f32>() / count;
        lumas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        FrameStats {
            mean,
            low: percentile(&lumas, 0.05),
            high: percentile(&lumas, 0.95),
            crushed: crushed as f32 / count,
            clipped: clipped as f32 / count,
            distinct: colours.len(),
        }
    }

    /// Whether this frame is inside the range a person can actually look at.
    ///
    /// Deliberately about brightness and clipping only. Whether a frame *should* be flat is
    /// not a rendering fault - a wall filling the screen is two colours and is perfectly
    /// correct - so [`Self::looks_flat`] is reported separately rather than folded in here.
    /// What this asks is whether the frame is broken, not whether it is interesting.
    pub fn is_readable(&self) -> bool {
        let stats = self.stats();
        stats.mean >= DARKEST_ACCEPTABLE_MEAN
            && stats.mean <= BRIGHTEST_ACCEPTABLE_MEAN
            && stats.clipped <= MAX_CLIPPED
    }

    /// Whether the frame has almost no variation in it.
    ///
    /// Worth knowing, and not automatically wrong: fog that reaches full opacity, a
    /// bloom that has eaten the contrast and a wall in your face all look like this. It
    /// is the one number here that needs somebody to look at the picture.
    pub fn looks_flat(&self) -> bool {
        self.stats().distinct < MIN_DISTINCT
    }

    /// One line for a log, so several frames can be compared by eye in a terminal.
    pub fn summary(&self) -> String {
        let stats = self.stats();
        format!(
            "{}x{} mean {:.3} p05 {:.3} p95 {:.3} crushed {:.1}% clipped {:.1}% colours {}",
            self.width,
            self.height,
            stats.mean,
            stats.low,
            stats.high,
            stats.crushed * 100.0,
            stats.clipped * 100.0,
            stats.distinct
        )
    }
}

/// A value from a sorted slice, nearest-rank and clamped to the ends.
fn percentile(sorted: &[f32], fraction: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (fraction * sorted.len() as f32).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

/// Write the frame as a 24-bit BMP, which every image viewer opens.
///
/// Flips the rows: the read-back is top-down and a BMP is bottom-up. Written by hand
/// because a PNG would mean a compression dependency for a debugging tool.
pub fn write_bmp(path: &std::path::Path, image: &FrameImage) -> std::io::Result<()> {
    let (width, height) = (image.width as usize, image.height as usize);
    // Each row is padded to a multiple of four bytes; at 3 bytes per pixel that only
    // bites when the width is odd.
    let stride = width * 3;
    let padded = (stride + 3) & !3;
    let image_bytes = padded * height;
    let header_bytes = 14 + 40;
    let mut out = Vec::with_capacity(header_bytes + image_bytes);

    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((header_bytes + image_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(header_bytes as u32).to_le_bytes());

    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(image_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);

    for y in (0..height).rev() {
        for x in 0..width {
            let pixel = &image.pixels[(y * width + x) * 4..];
            // Stored as BGRA, and a BMP wants BGR: the alpha byte is dropped.
            out.extend_from_slice(&pixel[0..3]);
        }
        out.extend(std::iter::repeat_n(0u8, padded - stride));
    }

    std::fs::write(path, out)
}

/// Write the frame as a PNG, uncompressed.
///
/// The point of a capture is to be looked at, and a tool that can only be judged by its
/// output numbers cannot show what a rendering bug looks like. Uncompressed "stored"
/// deflate blocks are a valid zlib stream and need no compression dependency: the file is
/// larger, and every viewer opens it.
pub fn write_png(path: &std::path::Path, image: &FrameImage) -> std::io::Result<()> {
    let (width, height) = (image.width as usize, image.height as usize);
    let mut raw = Vec::with_capacity(height * (1 + width * 3));
    for y in 0..height {
        // Filter type 0, none: the frames are small and every decoder has to support it.
        raw.push(0);
        for x in 0..width {
            let pixel = &image.pixels[(y * width + x) * 4..];
            raw.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);

    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bit, truecolour, no interlace
    write_chunk(&mut out, b"IHDR", &header);
    write_chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    write_chunk(&mut out, b"IEND", &[]);

    std::fs::write(path, out)
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A zlib stream of stored deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // deflate, 32k window, no dictionary
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    }
    for (index, block) in data.chunks(65_535).enumerate() {
        let last = (index + 1) * 65_535 >= data.len();
        out.push(if last { 1 } else { 0 });
        out.extend_from_slice(&(block.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Adler-32, as zlib defines it.
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + *byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// CRC-32 as PNG defines it: the reflected polynomial 0xedb88320, no final xor.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A solid image, which is what a wash or a black frame looks like numerically.
    fn solid(width: u32, height: u32, bgra: [u8; 4]) -> FrameImage {
        FrameImage {
            width,
            height,
            pixels: bgra.repeat((width * height) as usize),
        }
    }

    #[test]
    fn a_mid_grey_frame_has_the_brightness_it_asks_for() {
        // Brightness only. Whether a frame is *readable* also needs it to have a picture
        // in it, which a single flat grey deliberately does not.
        let image = solid(64, 64, [128, 128, 128, 255]);
        let stats = image.stats();
        assert!((stats.mean - 128.0 / 255.0).abs() < 0.01, "{stats:?}");
        assert!(stats.crushed == 0.0 && stats.clipped == 0.0, "{stats:?}");
    }

    #[test]
    fn a_black_frame_is_too_dark() {
        // The bug this whole module exists for: a frame that renders, and is unreadable.
        let image = solid(64, 64, [0, 0, 0, 255]);
        assert!(!image.is_readable(), "{:?}", image.stats());
        assert!(image.stats().crushed > 0.99);
    }

    #[test]
    fn a_white_frame_is_clipped() {
        let image = solid(64, 64, [255, 255, 255, 255]);
        let stats = image.stats();
        assert!(!image.is_readable(), "{stats:?}");
        assert!(stats.clipped > 0.99);
    }

    #[test]
    fn a_flat_wash_of_mid_grey_is_reported_as_flat() {
        // Correct average, no picture at all. Bright enough to read by the brightness
        // rule, and reported separately - because a wall filling the screen is flat too,
        // and folding the two together makes the number useless for both.
        let image = solid(64, 64, [120, 120, 120, 255]);
        let stats = image.stats();
        assert!((stats.mean - 120.0 / 255.0).abs() < 0.01);
        assert!(stats.distinct < MIN_DISTINCT, "{stats:?}");
        assert!(
            image.looks_flat(),
            "a flat frame should be reported as flat"
        );
        assert!(
            image.is_readable(),
            "brightness is fine; it is the content that is not"
        );
    }

    #[test]
    fn a_gradient_is_readable_and_has_many_colours() {
        // Three channels moving independently, because the colour count is measured after
        // quantising to 5 bits a channel and one channel alone can only be 32 colours.
        let (width, height) = (256u32, 32u32);
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[
                    (x % 256) as u8,
                    (y * 8 % 256) as u8,
                    ((x + y) % 256) as u8,
                    255,
                ]);
            }
        }
        let image = FrameImage {
            width,
            height,
            pixels,
        };
        let stats = image.stats();
        assert!(stats.distinct > MIN_DISTINCT, "{stats:?}");
        assert!(stats.low < 0.2 && stats.high > 0.8, "{stats:?}");
        assert!(image.is_readable(), "{stats:?}");
        assert!(!image.looks_flat(), "{stats:?}");
    }

    #[test]
    fn green_counts_for_more_than_blue() {
        // A green pixel must read as brighter than an equally valued blue one, or the
        // percentages are measuring the wrong thing.
        let green = luma(0, 255, 0);
        let blue = luma(0, 0, 255);
        assert!(green > blue * 3.0, "{green} against {blue}");
    }

    #[test]
    fn an_empty_frame_reports_zeroes() {
        let image = FrameImage {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
        let stats = image.stats();
        assert_eq!(stats.mean, 0.0);
        assert!(stats.distinct == 0);
        assert!(!image.is_readable(), "no pixels is not a picture");
        assert!(image.looks_flat());
    }

    #[test]
    fn percentiles_are_ordered_and_clamped() {
        let sorted: Vec<f32> = (0..=10).map(|i| i as f32 / 10.0).collect();
        assert_eq!(percentile(&sorted, 0.0), 0.0);
        assert_eq!(percentile(&sorted, 1.0), 1.0);
        let low = percentile(&sorted, 0.05);
        let high = percentile(&sorted, 0.95);
        assert!(low < high, "{low} .. {high}");
        assert_eq!(percentile(&[], 0.5), 0.0);
    }

    #[test]
    fn a_bmp_has_a_header_and_the_pixels() {
        let image = solid(2, 2, [1, 2, 3, 255]);
        let path = std::env::temp_dir().join("real_engine_capture_test.bmp");
        write_bmp(&path, &image).expect("writing the bmp");
        let bytes = std::fs::read(&path).expect("reading it back");
        // 14 byte file header + 40 byte info header + two 2x2 rows padded to 8 bytes.
        assert_eq!(bytes.len(), 14 + 40 + 16, "size");
        assert_eq!(&bytes[0..2], b"BM");
        // The bottom row comes first, and its first pixel is B, G, R.
        assert_eq!(&bytes[54..57], &[1, 2, 3]);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_png_has_the_signature_and_a_well_formed_header() {
        let image = solid(2, 2, [1, 2, 3, 255]);
        let path = std::env::temp_dir().join("real_engine_capture_test.png");
        write_png(&path, &image).expect("writing the png");
        let bytes = std::fs::read(&path).expect("reading it back");

        assert_eq!(
            &bytes[0..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            "signature"
        );
        // Eight bytes of signature, then a chunk: four of length, four of type, the data
        // and four of CRC.
        assert_eq!(&bytes[12..16], b"IHDR", "the first chunk is the header");
        assert_eq!(
            u32::from_be_bytes(bytes[8..12].try_into().unwrap()),
            13,
            "the header is 13 bytes"
        );
        assert_eq!(
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
            2,
            "width"
        );
        assert_eq!(
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
            2,
            "height"
        );
        // 8 bit, truecolour RGB, deflate, adaptive filtering, no interlace.
        assert_eq!(&bytes[24..29], &[8, 2, 0, 0, 0], "pixel format");

        // The image data follows, and the file ends with an empty IEND chunk.
        assert!(
            bytes.windows(4).any(|w| w == b"IDAT"),
            "no image data chunk"
        );
        assert_eq!(
            &bytes[bytes.len() - 8..bytes.len() - 4],
            b"IEND",
            "last chunk"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_crc_matches_the_png_specification() {
        // The worked example from the PNG specification, for "IEND".
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        // And an empty stream, so a chunk with no data cannot silently corrupt.
        assert_eq!(crc32(&[]), 0);
    }

    #[test]
    fn adler_matches_the_zlib_specification() {
        assert_eq!(adler32(b"abc"), 0x024d_0127);
        assert_eq!(adler32(&[]), 1);
    }

    #[test]
    fn a_stored_zlib_stream_starts_and_ends_correctly() {
        let stream = zlib_stored(b"hello");
        assert_eq!(&stream[0..2], &[0x78, 0x01], "zlib header");
        // One stored block: a final flag, the length, its complement, the data.
        assert_eq!(stream[2], 1, "one final stored block");
        assert_eq!(
            u16::from_le_bytes(stream[3..5].try_into().unwrap()),
            5,
            "length"
        );
        assert_eq!(
            u16::from_le_bytes(stream[5..7].try_into().unwrap()),
            !5u16,
            "the complement of the length"
        );
        assert_eq!(&stream[7..12], b"hello", "the data itself");
        // The checksum is the last four bytes.
        let adler = u32::from_be_bytes(stream[12..16].try_into().unwrap());
        assert_eq!(adler, adler32(b"hello"));
    }

    #[test]
    fn a_long_frame_is_split_into_several_blocks() {
        let data = vec![0u8; 200_000];
        let stream = zlib_stored(&data);
        // Four blocks: three full and one with the remainder.
        let blocks = stream.windows(5).filter(|w| w[1] == 0 && w[2] == 0).count();
        assert!(
            blocks >= 4,
            "{blocks} block headers in {} bytes",
            stream.len()
        );
        assert_eq!(stream.len(), 2 + 200_000 + 4 * 5 + 4, "header and footer");
    }
}
