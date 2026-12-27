use hlx_scene::{ImageFormat, ImageId, ImageResource};
use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;

use crate::error::PdfError;
use crate::pdf_import::{ImportedForm, import_first_page, is_pdf_file};

/// Default zlib compression level for embedded raster and content streams.
const ZLIB_LEVEL: u8 = 6;

/// Hard ceiling (256 MiB) on decompressed PNG image data to protect against zip bombs.
const MAX_DECOMPRESSED_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// 8-byte signature required at the start of every PNG stream.
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Device color space emitted into PDF image XObject dictionaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

/// Decoded and PDF-ready representation of a scene image payload.
#[derive(Debug, Clone)]
pub(crate) enum DecodedImage {
    /// Raw JPEG payload suitable for direct `/DCTDecode` embedding.
    Jpeg {
        width: u32,
        height: u32,
        bits_per_component: u8,
        color_space: ImageColorSpace,
        raw_bytes: Vec<u8>,
    },
    /// Flate-compressed raw sample stream with optional Flate-compressed `/SMask` alpha plane.
    FlateRaster {
        width: u32,
        height: u32,
        bits_per_component: u8,
        color_space: ImageColorSpace,
        compressed_samples: Vec<u8>,
        compressed_smask: Option<Vec<u8>>,
    },
    /// Flate-compressed Form XObject stream.
    FormXObject {
        width: f32,
        height: f32,
        compressed_content: Vec<u8>,
    },
    /// First page of an embedded PDF file together with its resources.
    ImportedPdf(ImportedForm),
}

impl DecodedImage {
    /// Crossed-out grey box that stands in for an image that cannot be read.
    pub(crate) fn placeholder() -> Self {
        const CONTENT: &[u8] = b"0.9 g 0 0 100 100 re f 0.55 G 1 w 0.5 0.5 99 99 re S \
            0 0 m 100 100 l 0 100 m 100 0 l S";
        Self::FormXObject {
            width: 100.0,
            height: 100.0,
            compressed_content: compress_to_vec_zlib(CONTENT, ZLIB_LEVEL),
        }
    }

    /// Number of additional indirect objects this image emits besides its XObject and `/SMask`.
    pub(crate) fn dependency_count(&self) -> usize {
        match self {
            Self::ImportedPdf(form) => form.dependency_count(),
            _ => 0,
        }
    }

    /// Returns `true` when the decoded image carries a separate soft-mask stream.
    pub(crate) fn has_soft_mask(&self) -> bool {
        matches!(
            self,
            Self::FlateRaster {
                compressed_smask: Some(_),
                ..
            }
        )
    }
}

/// Validates and decodes an image payload into a PDF-ready representation.
pub(crate) fn decode_image_for_pdf(
    resource: &ImageResource,
    bytes: &[u8],
) -> Result<DecodedImage, PdfError> {
    resource.validate()?;
    match resource.format {
        ImageFormat::Jpeg => decode_jpeg(resource.id, bytes),
        ImageFormat::Png => decode_png(resource.id, bytes),
        ImageFormat::PdfXObject => {
            let width = resource.intrinsic_size.width as f32;
            let height = resource.intrinsic_size.height as f32;
            if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
                return Err(PdfError::InvalidImage {
                    image_id: Some(resource.id),
                    reason: "Form XObject intrinsic dimensions must be finite and positive"
                        .to_string(),
                });
            }
            if is_pdf_file(bytes) {
                return import_first_page(bytes)
                    .map(DecodedImage::ImportedPdf)
                    .map_err(|reason| PdfError::InvalidImage {
                        image_id: Some(resource.id),
                        reason,
                    });
            }
            let compressed_content = compress_to_vec_zlib(bytes, ZLIB_LEVEL);
            Ok(DecodedImage::FormXObject {
                width,
                height,
                compressed_content,
            })
        }
        ImageFormat::Svg => Err(PdfError::InvalidImage {
            image_id: Some(resource.id),
            reason: "SVG must be lowered to vector Path items or rasterized before PDF emission"
                .to_string(),
        }),
    }
}

fn decode_jpeg(image_id: ImageId, bytes: &[u8]) -> Result<DecodedImage, PdfError> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: "missing JPEG SOI marker".to_string(),
        });
    }

    let mut pos = 2usize;
    while pos < bytes.len() {
        // Find marker prefix 0xFF (skipping any fill bytes).
        if bytes[pos] != 0xFF {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: format!("expected JPEG marker prefix at byte offset {pos}"),
            });
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        // Standalone markers with no payload length.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            // EOI or SOS reached without seeing a SOF marker.
            break;
        }

        if pos + 2 > bytes.len() {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: "truncated JPEG segment length".to_string(),
            });
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: "invalid JPEG segment length".to_string(),
            });
        }

        if matches!(marker, 0xC0..=0xC2) {
            if seg_len < 8 {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: "truncated JPEG SOF segment".to_string(),
                });
            }
            let bits_per_component = bytes[pos + 2];
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            let num_components = bytes[pos + 7];

            if width == 0 || height == 0 {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: "JPEG dimensions must be non-zero".to_string(),
                });
            }
            let color_space = match num_components {
                1 => ImageColorSpace::Gray,
                3 => ImageColorSpace::Rgb,
                4 => ImageColorSpace::Cmyk,
                other => {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: format!("unsupported JPEG component count: {other}"),
                    });
                }
            };
            return Ok(DecodedImage::Jpeg {
                width,
                height,
                bits_per_component,
                color_space,
                raw_bytes: bytes.to_vec(),
            });
        }

        pos += seg_len;
    }

    Err(PdfError::InvalidImage {
        image_id: Some(image_id),
        reason: "JPEG missing supported SOF0/SOF1/SOF2 frame header".to_string(),
    })
}

fn decode_png(image_id: ImageId, bytes: &[u8]) -> Result<DecodedImage, PdfError> {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..8] != PNG_SIGNATURE {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: "missing PNG signature".to_string(),
        });
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlaced = false;
    let mut ihdr_seen = false;
    let mut iend_seen = false;
    let mut palette: Option<Vec<u8>> = None;
    let mut trns: Option<Vec<u8>> = None;
    let mut idat = Vec::new();

    while pos < bytes.len() {
        if pos + 8 > bytes.len() {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: "truncated PNG chunk header".to_string(),
            });
        }
        let chunk_len =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        pos += 8;

        let data_end = pos.checked_add(chunk_len).ok_or(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: "PNG chunk length overflow".to_string(),
        })?;
        let crc_end = data_end.checked_add(4).ok_or(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: "PNG chunk CRC overflow".to_string(),
        })?;
        if crc_end > bytes.len() {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: "truncated PNG chunk payload".to_string(),
            });
        }

        let data = &bytes[pos..data_end];
        pos = crc_end;

        match chunk_type {
            b"IHDR" => {
                if data.len() != 13 {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "PNG IHDR chunk must be 13 bytes".to_string(),
                    });
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                bit_depth = data[8];
                color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];
                if width == 0 || height == 0 {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "PNG dimensions must be non-zero".to_string(),
                    });
                }
                if compression != 0 || filter != 0 {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "unsupported PNG compression or filter method".to_string(),
                    });
                }
                if interlace > 1 {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: format!("unsupported PNG interlace method {interlace}"),
                    });
                }
                interlaced = interlace == 1;
                ihdr_seen = true;
            }
            b"PLTE" => {
                if !data.len().is_multiple_of(3) {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "PNG PLTE length must be a multiple of 3".to_string(),
                    });
                }
                palette = Some(data.to_vec());
            }
            b"tRNS" => {
                trns = Some(data.to_vec());
            }
            b"IDAT" => {
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                iend_seen = true;
                break;
            }
            _ => {}
        }
    }

    if !ihdr_seen || !iend_seen || idat.is_empty() {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: "PNG missing required IHDR, IDAT, or IEND chunk".to_string(),
        });
    }

    let layout = PngLayout::new(image_id, width, height, bit_depth, color_type, interlaced)?;
    let filtered =
        decompress_to_vec_zlib_with_limit(&idat, layout.filtered_len).map_err(|err| {
            PdfError::StreamDecompressionFailed {
                reason: format!("PNG zlib inflate failed: {err:?}"),
            }
        })?;
    if filtered.len() != layout.filtered_len {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: format!(
                "PNG decompressed byte count {} does not match expected {}",
                filtered.len(),
                layout.filtered_len
            ),
        });
    }

    let (color_space, samples, smask) =
        layout.decode(image_id, &filtered, palette.as_deref(), trns.as_deref())?;

    let compressed_samples = compress_to_vec_zlib(&samples, ZLIB_LEVEL);
    let compressed_smask = smask.map(|a| compress_to_vec_zlib(&a, ZLIB_LEVEL));

    Ok(DecodedImage::FlateRaster {
        width,
        height,
        bits_per_component: 8,
        color_space,
        compressed_samples,
        compressed_smask,
    })
}

/// Adam7 passes as `(first column, first row, column step, row step)`.
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// One reduced image of a PNG stream; a non-interlaced PNG has exactly one.
#[derive(Debug, Clone, Copy)]
struct PngPass {
    x0: usize,
    y0: usize,
    dx: usize,
    dy: usize,
    width: usize,
    height: usize,
    /// Bytes per scanline, without the filter byte.
    row_bytes: usize,
}

/// Validated PNG geometry and sample format.
#[derive(Debug)]
struct PngLayout {
    width: usize,
    height: usize,
    bit_depth: u8,
    color_type: u8,
    channels: usize,
    passes: Vec<PngPass>,
    /// Exact length of the inflated `IDAT` stream.
    filtered_len: usize,
}

/// 8-bit color space, color samples and optional alpha plane.
type PngRaster = (ImageColorSpace, Vec<u8>, Option<Vec<u8>>);

impl PngLayout {
    fn new(
        image_id: ImageId,
        width: u32,
        height: u32,
        bit_depth: u8,
        color_type: u8,
        interlaced: bool,
    ) -> Result<Self, PdfError> {
        let invalid = |reason: String| PdfError::InvalidImage {
            image_id: Some(image_id),
            reason,
        };
        let (channels, depths): (usize, &[u8]) = match color_type {
            0 => (1, &[1, 2, 4, 8, 16]),
            2 => (3, &[8, 16]),
            3 => (1, &[1, 2, 4, 8]),
            4 => (2, &[8, 16]),
            6 => (4, &[8, 16]),
            other => return Err(invalid(format!("unsupported PNG color type {other}"))),
        };
        if !depths.contains(&bit_depth) {
            return Err(invalid(format!(
                "PNG color type {color_type} does not allow bit depth {bit_depth}"
            )));
        }

        let too_large = |size: u64| PdfError::StreamDecompressionFailed {
            reason: format!(
                "PNG expanded size {size} exceeds limit {MAX_DECOMPRESSED_IMAGE_BYTES}"
            ),
        };
        let limit = MAX_DECOMPRESSED_IMAGE_BYTES as u64;
        // Depths below 8 unpack to one byte per sample, so bound that size as well.
        let unpacked = (u64::from(width) * u64::from(height)).saturating_mul(channels as u64);
        if unpacked > limit {
            return Err(too_large(unpacked));
        }

        // Both sides are at most `limit` now, so the arithmetic below fits `usize`.
        let (width, height) = (width as usize, height as usize);
        let grid: &[(usize, usize, usize, usize)] =
            if interlaced { &ADAM7 } else { &[(0, 0, 1, 1)] };
        let mut passes = Vec::with_capacity(grid.len());
        let mut filtered_len = 0u64;
        for &(x0, y0, dx, dy) in grid {
            let pass_width = width.saturating_sub(x0).div_ceil(dx);
            let pass_height = height.saturating_sub(y0).div_ceil(dy);
            // Empty passes contribute no bytes at all, not even filter bytes.
            if pass_width == 0 || pass_height == 0 {
                continue;
            }
            let row_bytes =
                (pass_width as u64 * channels as u64 * u64::from(bit_depth)).div_ceil(8);
            filtered_len =
                filtered_len.saturating_add((row_bytes + 1).saturating_mul(pass_height as u64));
            if filtered_len > limit {
                return Err(too_large(filtered_len));
            }
            passes.push(PngPass {
                x0,
                y0,
                dx,
                dy,
                width: pass_width,
                height: pass_height,
                row_bytes: row_bytes as usize,
            });
        }

        Ok(Self {
            width,
            height,
            bit_depth,
            color_type,
            channels,
            passes,
            filtered_len: filtered_len as usize,
        })
    }

    /// Unfilters every pass of `filtered` (of length `filtered_len`) and places its pixels.
    fn decode(
        &self,
        image_id: ImageId,
        filtered: &[u8],
        palette: Option<&[u8]>,
        trns: Option<&[u8]>,
    ) -> Result<PngRaster, PdfError> {
        let palette = match (self.color_type, palette) {
            (3, None) => {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: "indexed PNG missing PLTE chunk".to_string(),
                });
            }
            (3, Some(plte)) => plte,
            _ => &[],
        };
        // `tRNS` holds one 16-bit value per gray or color channel; matching pixels are transparent.
        let gray_key = match (self.color_type, trns) {
            (0, Some(&[hi, lo, ..])) => Some(u16::from_be_bytes([hi, lo])),
            _ => None,
        };
        let rgb_key = match (self.color_type, trns) {
            (2, Some(&[r0, r1, g0, g1, b0, b1, ..])) => Some([
                u16::from_be_bytes([r0, r1]),
                u16::from_be_bytes([g0, g1]),
                u16::from_be_bytes([b0, b1]),
            ]),
            _ => None,
        };

        let (color_space, out_channels) = match self.color_type {
            0 | 4 => (ImageColorSpace::Gray, 1),
            _ => (ImageColorSpace::Rgb, 3),
        };
        let has_alpha = match self.color_type {
            0 => gray_key.is_some(),
            2 => rgb_key.is_some(),
            3 => trns.is_some(),
            _ => true,
        };
        let pixel_count = self.width * self.height;
        let mut color = vec![0u8; pixel_count * out_channels];
        let mut alpha = has_alpha.then(|| vec![255u8; pixel_count]);
        let filter_bpp = (self.channels * usize::from(self.bit_depth)).div_ceil(8);

        let mut rest = filtered;
        for pass in &self.passes {
            // Each pass is filtered on its own: its first scanline has no predecessor.
            let mut previous = vec![0u8; pass.row_bytes];
            let mut current = vec![0u8; pass.row_bytes];
            for row in 0..pass.height {
                let Some((line, tail)) = rest.split_at_checked(pass.row_bytes + 1) else {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "truncated PNG scanline".to_string(),
                    });
                };
                rest = tail;
                unfilter_png_scanline(image_id, line, &previous, &mut current, filter_bpp)?;

                let row_start = (pass.y0 + row * pass.dy) * self.width;
                for column in 0..pass.width {
                    let at = row_start + pass.x0 + column * pass.dx;
                    let first = column * self.channels;
                    let mut samples = [0u16; 4];
                    for (channel, sample) in samples.iter_mut().take(self.channels).enumerate() {
                        *sample = png_sample(&current, first + channel, self.bit_depth);
                    }
                    let eight = |sample| to_eight_bits(sample, self.bit_depth);
                    let (pixel_alpha, pixel) = match self.color_type {
                        0 => {
                            let a = if gray_key == Some(samples[0]) { 0 } else { 255 };
                            (a, [eight(samples[0]), 0, 0])
                        }
                        2 => {
                            let rgb = [samples[0], samples[1], samples[2]];
                            let a = if rgb_key == Some(rgb) { 0 } else { 255 };
                            (a, rgb.map(eight))
                        }
                        3 => {
                            let index = usize::from(samples[0]);
                            let Some(&[r, g, b]) = palette.get(index * 3..index * 3 + 3) else {
                                return Err(PdfError::InvalidImage {
                                    image_id: Some(image_id),
                                    reason: format!("PNG palette index {index} out of bounds"),
                                });
                            };
                            let a = trns.and_then(|t| t.get(index)).copied().unwrap_or(255);
                            (a, [r, g, b])
                        }
                        4 => (eight(samples[1]), [eight(samples[0]), 0, 0]),
                        _ => (
                            eight(samples[3]),
                            [eight(samples[0]), eight(samples[1]), eight(samples[2])],
                        ),
                    };
                    color[at * out_channels..(at + 1) * out_channels]
                        .copy_from_slice(&pixel[..out_channels]);
                    if let Some(alpha) = &mut alpha {
                        alpha[at] = pixel_alpha;
                    }
                }
                std::mem::swap(&mut previous, &mut current);
            }
        }

        Ok((color_space, color, alpha))
    }
}

/// Reads sample number `index` of an unfiltered scanline, packed from the high bits down.
fn png_sample(row: &[u8], index: usize, bit_depth: u8) -> u16 {
    match bit_depth {
        16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
        8 => u16::from(row[index]),
        depth => {
            let bit = index * usize::from(depth);
            let shift = 8 - usize::from(depth) - bit % 8;
            u16::from(row[bit / 8] >> shift) & ((1 << depth) - 1)
        }
    }
}

/// Scales a sample to 8 bits, rounding `sample * 255 / max` to the nearest integer.
///
/// Depths 1, 2 and 4 scale exactly. PDF could hold 16-bit samples, but 8 bits are enough for
/// display and print and keep files small.
fn to_eight_bits(sample: u16, bit_depth: u8) -> u8 {
    let max = (1u32 << bit_depth) - 1;
    ((u32::from(sample) * 255 + max / 2) / max) as u8
}

/// Reverses the filter of one scanline: `line` is the filter byte followed by the filtered bytes.
fn unfilter_png_scanline(
    image_id: ImageId,
    line: &[u8],
    prev: &[u8],
    dst: &mut [u8],
    bpp: usize,
) -> Result<(), PdfError> {
    let (filter_type, src) = (line[0], &line[1..]);
    for i in 0..dst.len() {
        let a = if i >= bpp { dst[i - bpp] } else { 0 };
        let b = prev[i];
        let c = if i >= bpp { prev[i - bpp] } else { 0 };
        let predicted = match filter_type {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
            4 => paeth_predictor(a, b, c),
            other => {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: format!("invalid PNG scanline filter type {other}"),
                });
            }
        };
        dst[i] = src[i].wrapping_add(predicted);
    }
    Ok(())
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = i32::from(a);
    let bi = i32::from(b);
    let ci = i32::from(c);
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::inflate::decompress_to_vec_zlib;

    fn png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        out.extend_from_slice(&0u32.to_be_bytes());
    }

    /// One-row, 8-bit PNG of `width` pixels with `color_type`, optional `tRNS`, and the raw row.
    fn one_row_png(color_type: u8, width: u32, trns: Option<&[u8]>, row: &[u8]) -> Vec<u8> {
        let mut out = PNG_SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
        png_chunk(&mut out, b"IHDR", &ihdr);
        if let Some(trns) = trns {
            png_chunk(&mut out, b"tRNS", trns);
        }
        let mut filtered = vec![0u8];
        filtered.extend_from_slice(row);
        png_chunk(&mut out, b"IDAT", &compress_to_vec_zlib(&filtered, 6));
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    fn smask_of(bytes: &[u8]) -> Option<Vec<u8>> {
        match decode_png(ImageId::from_raw(1), bytes).expect("valid PNG") {
            DecodedImage::FlateRaster {
                compressed_smask, ..
            } => compressed_smask.map(|c| decompress_to_vec_zlib(&c).expect("smask inflates")),
            other => panic!("unexpected image {other:?}"),
        }
    }

    #[test]
    fn gray_trns_value_becomes_a_transparent_soft_mask() {
        let png = one_row_png(0, 3, Some(&[0, 7]), &[7, 9, 7]);
        assert_eq!(smask_of(&png), Some(vec![0, 255, 0]));
        let opaque = one_row_png(0, 3, None, &[7, 9, 7]);
        assert_eq!(smask_of(&opaque), None);
    }

    #[test]
    fn rgb_trns_colour_becomes_a_transparent_soft_mask() {
        let png = one_row_png(2, 2, Some(&[0, 1, 0, 2, 0, 3]), &[1, 2, 3, 4, 5, 6]);
        assert_eq!(smask_of(&png), Some(vec![0, 255]));
        let opaque = one_row_png(2, 2, None, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(smask_of(&opaque), None);
    }

    /// Color type, legal bit depths and samples per pixel.
    const FORMATS: [(u8, &[u8], usize); 5] = [
        (0, &[1, 2, 4, 8, 16], 1),
        (2, &[8, 16], 3),
        (3, &[1, 2, 4, 8], 1),
        (4, &[8, 16], 2),
        (6, &[8, 16], 4),
    ];

    /// Repeatable sample values that use the whole range of the depth.
    fn sample(x: usize, y: usize, channel: usize, depth: u8) -> u16 {
        let mixed = (x * 7919 + y * 104_729 + channel * 1_299_709 + x * y * 31) % 65_537;
        (mixed as u32 & ((1u32 << depth) - 1)) as u16
    }

    fn pack(samples: &[u16], depth: u8) -> Vec<u8> {
        let mut bits = Vec::new();
        for &value in samples {
            for bit in (0..depth).rev() {
                bits.push(((value >> bit) & 1) as u8);
            }
        }
        bits.chunks(8)
            .map(|byte| (0..8).fold(0, |acc, i| (acc << 1) | byte.get(i).unwrap_or(&0)))
            .collect()
    }

    fn palette_entry(index: usize) -> [u8; 3] {
        [index as u8, 255 - index as u8, (index * 37) as u8]
    }

    /// Encodes `sample` values as a PNG, using a different filter type on every scanline.
    fn encode_png(
        color_type: u8,
        depth: u8,
        interlaced: bool,
        width: usize,
        height: usize,
        trns: Option<&[u8]>,
    ) -> Vec<u8> {
        let channels = FORMATS
            .iter()
            .find(|f| f.0 == color_type)
            .expect("format")
            .2;
        let mut out = PNG_SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[depth, color_type, 0, 0, u8::from(interlaced)]);
        png_chunk(&mut out, b"IHDR", &ihdr);
        if color_type == 3 {
            let plte: Vec<u8> = (0..1usize << depth).flat_map(palette_entry).collect();
            png_chunk(&mut out, b"PLTE", &plte);
        }
        if let Some(trns) = trns {
            png_chunk(&mut out, b"tRNS", trns);
        }

        // Which Adam7 pass each pixel of an 8x8 tile belongs to (PNG specification, 8.2).
        const TILE: [&[u8; 8]; 8] = [
            b"16462646",
            b"77777777",
            b"56565656",
            b"77777777",
            b"36463646",
            b"77777777",
            b"56565656",
            b"77777777",
        ];
        let passes: &[u8] = if interlaced { b"1234567" } else { b"0" };
        let bpp = (channels * usize::from(depth)).div_ceil(8);
        let mut filtered = Vec::new();
        let mut line = 0usize;
        for &pass in passes {
            let mut prev: Vec<u8> = Vec::new();
            for y in 0..height {
                let columns: Vec<usize> = (0..width)
                    .filter(|&x| !interlaced || TILE[y % 8][x % 8] == pass)
                    .collect();
                if columns.is_empty() {
                    continue;
                }
                let samples: Vec<u16> = columns
                    .iter()
                    .flat_map(|&x| (0..channels).map(move |c| sample(x, y, c, depth)))
                    .collect();
                let raw = pack(&samples, depth);
                prev.resize(raw.len(), 0);
                let filter = (line % 5) as u8;
                line += 1;
                filtered.push(filter);
                for i in 0..raw.len() {
                    let a = if i >= bpp { raw[i - bpp] } else { 0 };
                    let c = if i >= bpp { prev[i - bpp] } else { 0 };
                    let predicted = match filter {
                        0 => 0,
                        1 => a,
                        2 => prev[i],
                        3 => ((u16::from(a) + u16::from(prev[i])) / 2) as u8,
                        _ => paeth_predictor(a, prev[i], c),
                    };
                    filtered.push(raw[i].wrapping_sub(predicted));
                }
                prev = raw;
            }
        }
        png_chunk(&mut out, b"IDAT", &compress_to_vec_zlib(&filtered, 6));
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    fn raster_of(bytes: &[u8]) -> (ImageColorSpace, Vec<u8>, Option<Vec<u8>>) {
        match decode_png(ImageId::from_raw(1), bytes).expect("valid PNG") {
            DecodedImage::FlateRaster {
                color_space,
                bits_per_component,
                compressed_samples,
                compressed_smask,
                ..
            } => {
                assert_eq!(bits_per_component, 8);
                let inflate = |c: Vec<u8>| decompress_to_vec_zlib(&c).expect("stream inflates");
                (
                    color_space,
                    inflate(compressed_samples),
                    compressed_smask.map(inflate),
                )
            }
            other => panic!("unexpected image {other:?}"),
        }
    }

    #[test]
    fn every_color_type_depth_and_interlacing_decodes_to_the_same_pixels() {
        let sizes = [(1, 1), (2, 3), (5, 1), (1, 9), (8, 8), (13, 11), (17, 4)];
        for (color_type, depths, channels) in FORMATS {
            for &depth in depths {
                for (width, height) in sizes {
                    for interlaced in [false, true] {
                        for with_trns in [false, true] {
                            if with_trns && color_type > 3 {
                                continue;
                            }
                            check_decoding(
                                (color_type, depth, channels),
                                (width, height),
                                interlaced,
                                with_trns,
                            );
                        }
                    }
                }
            }
        }
    }

    fn check_decoding(
        (color_type, depth, channels): (u8, u8, usize),
        (width, height): (usize, usize),
        interlaced: bool,
        with_trns: bool,
    ) {
        let max = f64::from((1u32 << depth) - 1);
        let eight = |v: u16| (f64::from(v) * 255.0 / max).round() as u8;
        // Make the first pixel's color the transparent one.
        let key: Vec<u8> = (0..channels)
            .flat_map(|c| sample(0, 0, c, depth).to_be_bytes())
            .collect();
        let trns = with_trns.then(|| match color_type {
            3 => vec![0, 128],
            _ => key,
        });

        let mut color = Vec::new();
        let mut alpha = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let s: Vec<u16> = (0..channels).map(|c| sample(x, y, c, depth)).collect();
                let first: Vec<u16> = (0..channels).map(|c| sample(0, 0, c, depth)).collect();
                let keyed = if s == first { 0 } else { 255 };
                match color_type {
                    0 => {
                        color.push(eight(s[0]));
                        alpha.push(keyed);
                    }
                    2 => {
                        color.extend(s.iter().map(|&v| eight(v)));
                        alpha.push(keyed);
                    }
                    3 => {
                        color.extend_from_slice(&palette_entry(usize::from(s[0])));
                        alpha.push(*[0, 128].get(usize::from(s[0])).unwrap_or(&255));
                    }
                    4 => {
                        color.push(eight(s[0]));
                        alpha.push(eight(s[1]));
                    }
                    _ => {
                        color.extend(s[..3].iter().map(|&v| eight(v)));
                        alpha.push(eight(s[3]));
                    }
                }
            }
        }
        let space = match color_type {
            0 | 4 => ImageColorSpace::Gray,
            _ => ImageColorSpace::Rgb,
        };
        let alpha = (with_trns || color_type >= 4).then_some(alpha);

        let png = encode_png(
            color_type,
            depth,
            interlaced,
            width,
            height,
            trns.as_deref(),
        );
        assert_eq!(
            raster_of(&png),
            (space, color, alpha),
            "color type {color_type}, depth {depth}, {width}x{height}, \
             interlaced {interlaced}, tRNS {with_trns}"
        );
    }

    #[test]
    fn sixteen_bit_samples_round_to_the_nearest_eight_bit_value() {
        for (sample, expected) in [(0, 0), (128, 0), (129, 1), (32_896, 128), (65_535, 255)] {
            assert_eq!(to_eight_bits(sample, 16), expected, "sample {sample}");
        }
    }

    #[test]
    fn truncated_files_are_rejected() {
        for interlaced in [false, true] {
            let png = encode_png(3, 4, interlaced, 9, 9, None);
            for len in 0..png.len() {
                assert!(
                    decode_png(ImageId::from_raw(1), &png[..len]).is_err(),
                    "{len} of {} bytes",
                    png.len()
                );
            }
        }
    }

    #[test]
    fn damaged_files_never_panic() {
        for (color_type, depths, _) in FORMATS {
            for &depth in depths {
                let png = encode_png(color_type, depth, depth < 8, 9, 7, Some(&[0; 6]));
                for at in 0..png.len() {
                    for value in [0, 1, 7, 16, 0x7F, 0xFF, png[at] ^ 0x80] {
                        let mut damaged = png.clone();
                        damaged[at] = value;
                        let _ = decode_png(ImageId::from_raw(1), &damaged);
                    }
                }
            }
        }
    }

    /// A PNG with the given header fields around an arbitrary `IDAT` payload.
    fn raw_png(width: u32, height: u32, header: [u8; 5], filtered: &[u8]) -> Vec<u8> {
        let mut out = PNG_SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&header);
        png_chunk(&mut out, b"IHDR", &ihdr);
        png_chunk(&mut out, b"IDAT", &compress_to_vec_zlib(filtered, 6));
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn corrupt_files_report_typed_errors() {
        let reason = |png: Vec<u8>| {
            decode_png(ImageId::from_raw(1), &png)
                .expect_err("corrupt PNG")
                .to_string()
        };
        let cases = [
            (raw_png(1, 1, [3, 0, 0, 0, 0], &[0, 0]), "bit depth"),
            (raw_png(1, 1, [16, 3, 0, 0, 0], &[0, 0]), "bit depth"),
            (raw_png(1, 1, [4, 2, 0, 0, 0], &[0, 0]), "bit depth"),
            (raw_png(1, 1, [8, 5, 0, 0, 0], &[0, 0]), "color type"),
            (raw_png(1, 1, [8, 0, 0, 0, 2], &[0, 0]), "interlace"),
            (raw_png(1, 1, [8, 0, 0, 0, 0], &[9, 0]), "filter type"),
            (raw_png(1, 1, [8, 0, 0, 0, 0], &[0]), "does not match"),
            (raw_png(1, 1, [8, 0, 0, 0, 0], &[0, 0, 0]), "inflate"),
            (raw_png(1, 1, [8, 3, 0, 0, 0], &[0, 0]), "PLTE"),
            (raw_png(0, 1, [8, 0, 0, 0, 0], &[0]), "non-zero"),
            (
                raw_png(u32::MAX, u32::MAX, [16, 6, 0, 0, 1], &[0]),
                "exceeds limit",
            ),
            // One bit per pixel inflates to 33 MB but would unpack to 268 MB.
            (
                raw_png(16_385, 16_385, [1, 0, 0, 0, 0], &[0]),
                "exceeds limit",
            ),
        ];
        for (png, expected) in cases {
            let message = reason(png);
            assert!(message.contains(expected), "{message} lacks {expected}");
        }
    }
}
