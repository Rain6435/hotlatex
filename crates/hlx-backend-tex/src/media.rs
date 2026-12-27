//! Pure-Rust media dimension and PDF bounding-box probing (`SPIC` / `GPIC`).
//!
//! Parses PNG headers (`IHDR` + `pHYs` DPI), JPEG headers (`SOF` + `JFIF`/`EXIF` DPI),
//! and embedded PDF `/MediaBox` / `/CropBox` rectangles via `hayro-syntax` without `unsafe`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use hayro_syntax::Pdf as HayroPdf;
use hayro_syntax::page::Rotation;
use hlx_scene::{ContentHash, ImageFormat, Size};

const MAX_PNG_CHUNKS: usize = 4096;
const MAX_JPEG_SEGMENTS: usize = 4096;
const MAX_PDF_BYTES: usize = 128 * 1024 * 1024;
const DEFAULT_DPI: f64 = 72.0;

/// Probed media metadata including intrinsic format, PDF-point bounding box, and optional DPI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaBounds {
    /// Detected image/figure format.
    pub format: ImageFormat,
    /// Bounding box `[x0, y0, x1, y1]` in PDF points (`1 bp = 1/72 in`).
    pub bounds: [f64; 4],
    /// Pixel dimensions `(width, height)` for raster images.
    pub pixel_size: Option<(u32, u32)>,
    /// Horizontal and vertical DPI for raster images, if encoded in metadata.
    pub dpi: Option<(f64, f64)>,
}

impl MediaBounds {
    /// Returns the non-negative box [`Size`] in PDF points.
    #[must_use]
    pub fn size_pt(&self) -> Size {
        Size {
            width: canonicalize_zero((self.bounds[2] - self.bounds[0]).abs()),
            height: canonicalize_zero((self.bounds[3] - self.bounds[1]).abs()),
        }
    }
}

/// Content-addressed `(path, ContentHash, kind, page) -> [x0, y0, x1, y1]` bounding-box cache.
#[derive(Debug, Default, Clone)]
pub struct PicBoundsCache {
    entries: BTreeMap<(String, ContentHash, u8, u32), [f64; 4]>,
    hits: u64,
    misses: u64,
}

impl PicBoundsCache {
    /// Creates an empty [`PicBoundsCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of cached entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns cumulative cache hits.
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Returns cumulative cache misses.
    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// Clears all cached entries (preserving cumulative counters).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Looks up cached bounds for `(path, content_hash, kind, page)`.
    pub fn get(
        &mut self,
        path: &str,
        content_hash: ContentHash,
        kind: u8,
        page: u32,
    ) -> Option<[f64; 4]> {
        let key = (path.to_owned(), content_hash, kind, page);
        if let Some(&bounds) = self.entries.get(&key) {
            self.hits = self.hits.saturating_add(1);
            Some(bounds)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Inserts bounds for `(path, content_hash, kind, page)` after canonicalizing `-0.0`.
    pub fn insert(
        &mut self,
        path: String,
        content_hash: ContentHash,
        kind: u8,
        page: u32,
        bounds: [f64; 4],
    ) {
        let canonical = bounds.map(canonicalize_zero);
        self.entries
            .insert((path, content_hash, kind, page), canonical);
    }

    /// Returns cached bounds if `(path, content_hash, kind, page)` is already cached; otherwise
    /// probes `bytes`, stores the result on success, and returns it.
    pub fn probe_or_get(
        &mut self,
        path: &str,
        content_hash: ContentHash,
        kind: u8,
        page: u32,
        bytes: &[u8],
    ) -> Option<[f64; 4]> {
        if let Some(bounds) = self.get(path, content_hash, kind, page) {
            return Some(bounds);
        }
        let probed = probe_media(bytes, path, kind, page)?;
        self.insert(path.to_owned(), content_hash, kind, page, probed.bounds);
        Some(probed.bounds)
    }
}

/// Probes PNG, JPEG, or embedded PDF dimensions and bounding boxes in pure Rust.
#[must_use]
pub fn probe_media(bytes: &[u8], path_hint: &str, box_type: u8, page: u32) -> Option<MediaBounds> {
    if let Some(png) = probe_png(bytes) {
        return Some(png);
    }
    if let Some(jpeg) = probe_jpeg(bytes) {
        return Some(jpeg);
    }
    let looks_like_pdf = path_hint.to_ascii_lowercase().ends_with(".pdf")
        || bytes
            .get(..1024)
            .unwrap_or(bytes)
            .windows(5)
            .any(|w| w == b"%PDF-");
    if looks_like_pdf {
        return probe_pdf_page_bounds(bytes, page, box_type);
    }
    None
}

/// Probes pixel dimensions and `pHYs` DPI from PNG bytes without panicking.
#[must_use]
pub fn probe_png(bytes: &[u8]) -> Option<MediaBounds> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 33 || bytes.get(0..8)? != PNG_SIG {
        return None;
    }

    let mut offset = 8usize;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut dpi: Option<(f64, f64)> = None;

    for chunk_idx in 0..MAX_PNG_CHUNKS {
        let len_bytes: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
        let chunk_len = usize::try_from(u32::from_be_bytes(len_bytes)).ok()?;
        let chunk_type: [u8; 4] = bytes.get(offset + 4..offset + 8)?.try_into().ok()?;
        let data_start = offset.checked_add(8)?;
        let data_end = data_start.checked_add(chunk_len)?;
        let next_offset = data_end.checked_add(4)?;
        if next_offset > bytes.len() {
            break;
        }
        let data = bytes.get(data_start..data_end)?;

        if chunk_idx == 0 {
            if &chunk_type != b"IHDR" || chunk_len < 13 {
                return None;
            }
            let w = u32::from_be_bytes(data.get(0..4)?.try_into().ok()?);
            let h = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?);
            if w == 0 || h == 0 {
                return None;
            }
            width = Some(w);
            height = Some(h);
        } else if &chunk_type == b"pHYs" && chunk_len >= 9 {
            let ppu_x = u32::from_be_bytes(data.get(0..4)?.try_into().ok()?);
            let ppu_y = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?);
            let unit = *data.get(8)?;
            if unit == 1 && ppu_x > 0 && ppu_y > 0 {
                dpi = Some((f64::from(ppu_x) * 0.0254, f64::from(ppu_y) * 0.0254));
            }
        } else if &chunk_type == b"IDAT" || &chunk_type == b"IEND" {
            break;
        }

        offset = next_offset;
        if offset >= bytes.len() {
            break;
        }
    }

    let (w, h) = (width?, height?);
    let (dpi_x, dpi_y) = dpi.unwrap_or((DEFAULT_DPI, DEFAULT_DPI));
    let w_pt = canonicalize_zero(f64::from(w) * DEFAULT_DPI / dpi_x);
    let h_pt = canonicalize_zero(f64::from(h) * DEFAULT_DPI / dpi_y);

    Some(MediaBounds {
        format: ImageFormat::Png,
        bounds: [0.0, 0.0, w_pt, h_pt],
        pixel_size: Some((w, h)),
        dpi,
    })
}

/// Probes pixel dimensions and `JFIF` / `EXIF` DPI from JPEG bytes without panicking.
#[must_use]
pub fn probe_jpeg(bytes: &[u8]) -> Option<MediaBounds> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }

    let mut i = 2usize;
    let mut dpi: Option<(f64, f64)> = None;

    for _ in 0..MAX_JPEG_SEGMENTS {
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;

        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }

        let len_bytes: [u8; 2] = bytes.get(i..i + 2)?.try_into().ok()?;
        let seg_len = usize::from(u16::from_be_bytes(len_bytes));
        if seg_len < 2 {
            return None;
        }
        let seg_end = i.checked_add(seg_len)?;
        if seg_end > bytes.len() {
            return None;
        }
        let payload = bytes.get(i + 2..seg_end)?;

        // APP0 JFIF density.
        if marker == 0xE0 && payload.starts_with(b"JFIF\0") && payload.len() >= 12 && dpi.is_none()
        {
            let units = payload[7];
            let x_dens = u16::from_be_bytes([payload[8], payload[9]]);
            let y_dens = u16::from_be_bytes([payload[10], payload[11]]);
            if x_dens > 0 && y_dens > 0 {
                match units {
                    1 => dpi = Some((f64::from(x_dens), f64::from(y_dens))),
                    2 => dpi = Some((f64::from(x_dens) * 2.54, f64::from(y_dens) * 2.54)),
                    _ => {}
                }
            }
        }

        // APP1 EXIF TIFF IFD0 density fallback.
        if marker == 0xE1
            && payload.starts_with(b"Exif\0\0")
            && dpi.is_none()
            && let Some(exif_dpi) = parse_exif_dpi(payload.get(6..)?)
        {
            dpi = Some(exif_dpi);
        }

        // All SOF frame headers (baseline, extended, progressive, lossless, differential, arithmetic).
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if payload.len() < 5 {
                return None;
            }
            let h = u16::from_be_bytes([payload[1], payload[2]]);
            let w = u16::from_be_bytes([payload[3], payload[4]]);
            if w == 0 || h == 0 {
                return None;
            }
            let (w_u32, h_u32) = (u32::from(w), u32::from(h));
            let (dpi_x, dpi_y) = dpi.unwrap_or((DEFAULT_DPI, DEFAULT_DPI));
            let w_pt = canonicalize_zero(f64::from(w_u32) * DEFAULT_DPI / dpi_x);
            let h_pt = canonicalize_zero(f64::from(h_u32) * DEFAULT_DPI / dpi_y);
            return Some(MediaBounds {
                format: ImageFormat::Jpeg,
                bounds: [0.0, 0.0, w_pt, h_pt],
                pixel_size: Some((w_u32, h_u32)),
                dpi,
            });
        }

        i = seg_end;
    }

    None
}

/// Probes `/MediaBox` / `/CropBox` bounds of 1-based `page` inside PDF `bytes` via `hayro-syntax`.
///
/// `box_type == 2` selects `/MediaBox`; all other values select the intersected `/CropBox`
/// (which falls back to `/MediaBox` when `/CropBox` is omitted). `page == 0` is treated as page
/// `1`.
#[must_use]
pub fn probe_pdf_page_bounds(bytes: &[u8], page: u32, box_type: u8) -> Option<MediaBounds> {
    if bytes.is_empty() || bytes.len() > MAX_PDF_BYTES {
        return None;
    }
    let pdf = HayroPdf::new(Arc::new(bytes.to_vec())).ok()?;
    let page_idx = usize::try_from(page.saturating_sub(1)).ok()?;
    let pdf_page = pdf.pages().get(page_idx)?;
    let rect = if box_type == 2 {
        pdf_page.media_box()
    } else {
        pdf_page.intersected_crop_box()
    };
    if !rect.x0.is_finite() || !rect.y0.is_finite() || !rect.x1.is_finite() || !rect.y1.is_finite()
    {
        return None;
    }
    // `/Rotate 90` and `/Rotate 270` display the page with its sides swapped.
    let (x1, y1) = match pdf_page.rotation() {
        Rotation::None | Rotation::Flipped => (rect.x1, rect.y1),
        Rotation::Horizontal | Rotation::FlippedHorizontal => {
            (rect.x0 + (rect.y1 - rect.y0), rect.y0 + (rect.x1 - rect.x0))
        }
    };
    Some(MediaBounds {
        format: ImageFormat::PdfXObject,
        bounds: [
            canonicalize_zero(rect.x0),
            canonicalize_zero(rect.y0),
            canonicalize_zero(x1),
            canonicalize_zero(y1),
        ],
        pixel_size: None,
        dpi: None,
    })
}

fn parse_exif_dpi(tiff: &[u8]) -> Option<(f64, f64)> {
    if tiff.len() < 8 {
        return None;
    }
    let little_endian = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read_u16(tiff, 2, little_endian)? != 42 {
        return None;
    }
    let ifd_offset = usize::try_from(read_u32(tiff, 4, little_endian)?).ok()?;
    let entry_count = usize::from(read_u16(tiff, ifd_offset, little_endian)?).min(256);

    let mut x_res: Option<f64> = None;
    let mut y_res: Option<f64> = None;
    let mut unit: u16 = 2; // EXIF default: inches.

    for idx in 0..entry_count {
        let base = ifd_offset
            .checked_add(2)?
            .checked_add(idx.checked_mul(12)?)?;
        let tag = read_u16(tiff, base, little_endian)?;
        let field_type = read_u16(tiff, base + 2, little_endian)?;
        let count = read_u32(tiff, base + 4, little_endian)?;
        match tag {
            0x011A | 0x011B if field_type == 5 && count == 1 => {
                let val_off = usize::try_from(read_u32(tiff, base + 8, little_endian)?).ok()?;
                let num = read_u32(tiff, val_off, little_endian)?;
                let den = read_u32(tiff, val_off + 4, little_endian)?;
                if den > 0 && num > 0 {
                    let val = f64::from(num) / f64::from(den);
                    if tag == 0x011A {
                        x_res = Some(val);
                    } else {
                        y_res = Some(val);
                    }
                }
            }
            0x0128 if field_type == 3 && count == 1 => {
                unit = read_u16(tiff, base + 8, little_endian)?;
            }
            _ => {}
        }
    }

    let (rx, ry) = (x_res?, y_res?);
    if !rx.is_finite() || !ry.is_finite() || rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    match unit {
        2 => Some((rx, ry)),
        3 => Some((rx * 2.54, ry * 2.54)),
        _ => None,
    }
}

fn read_u16(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(if little_endian {
        u16::from_le_bytes(slice)
    } else {
        u16::from_be_bytes(slice)
    })
}

fn read_u32(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(if little_endian {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

#[inline]
fn canonicalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}
