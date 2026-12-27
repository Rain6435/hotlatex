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
                if interlace != 0 {
                    return Err(PdfError::InvalidImage {
                        image_id: Some(image_id),
                        reason: "interlaced PNG images are not supported".to_string(),
                    });
                }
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

    if bit_depth != 8 {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: format!("unsupported PNG bit depth {bit_depth} (only 8-bit is supported)"),
        });
    }

    let bpp = match color_type {
        0 | 3 => 1usize,
        2 => 3usize,
        4 => 2usize,
        6 => 4usize,
        other => {
            return Err(PdfError::InvalidImage {
                image_id: Some(image_id),
                reason: format!("unsupported PNG color type {other}"),
            });
        }
    };

    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.checked_mul(bpp).ok_or(PdfError::IntegerOverflow {
        context: "PNG row byte size",
    })?;
    let stride = row_bytes.checked_add(1).ok_or(PdfError::IntegerOverflow {
        context: "PNG filtered scanline stride",
    })?;
    let expected_len = stride.checked_mul(h).ok_or(PdfError::IntegerOverflow {
        context: "PNG decompressed size",
    })?;
    if expected_len > MAX_DECOMPRESSED_IMAGE_BYTES {
        return Err(PdfError::StreamDecompressionFailed {
            reason: format!(
                "PNG expanded size {expected_len} exceeds limit {MAX_DECOMPRESSED_IMAGE_BYTES}"
            ),
        });
    }

    let filtered = decompress_to_vec_zlib_with_limit(&idat, expected_len).map_err(|err| {
        PdfError::StreamDecompressionFailed {
            reason: format!("PNG zlib inflate failed: {err:?}"),
        }
    })?;
    if filtered.len() != expected_len {
        return Err(PdfError::InvalidImage {
            image_id: Some(image_id),
            reason: format!(
                "PNG decompressed byte count {} does not match expected {expected_len}",
                filtered.len()
            ),
        });
    }

    let raw = unfilter_png_scanlines(image_id, &filtered, h, row_bytes, bpp)?;
    let pixel_count = w.checked_mul(h).ok_or(PdfError::IntegerOverflow {
        context: "PNG pixel count",
    })?;

    let (color_space, samples, smask): (ImageColorSpace, Vec<u8>, Option<Vec<u8>>) =
        match color_type {
            0 => {
                // One 16-bit gray value; with 8-bit samples only a zero high byte can match.
                let key = match trns.as_deref() {
                    Some([0, gray, ..]) => Some(*gray),
                    _ => None,
                };
                let smask = key.map(|key| {
                    raw.iter()
                        .map(|&sample| if sample == key { 0 } else { 255 })
                        .collect::<Vec<u8>>()
                });
                (ImageColorSpace::Gray, raw, smask)
            }
            2 => {
                // One 16-bit value per channel; pixels equal to it are fully transparent.
                let key = match trns.as_deref() {
                    Some([0, r, 0, g, 0, b, ..]) => Some([*r, *g, *b]),
                    _ => None,
                };
                let smask = key.map(|key| {
                    raw.as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&pixel| if pixel == key { 0 } else { 255 })
                        .collect::<Vec<u8>>()
                });
                (ImageColorSpace::Rgb, raw, smask)
            }
            3 => {
                let plte = palette.ok_or(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: "indexed PNG missing PLTE chunk".to_string(),
                })?;
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                let mut alpha = trns.as_ref().map(|_| Vec::with_capacity(pixel_count));
                for &idx in &raw {
                    let base = usize::from(idx) * 3;
                    if base + 3 > plte.len() {
                        return Err(PdfError::InvalidImage {
                            image_id: Some(image_id),
                            reason: format!("PNG palette index {idx} out of bounds"),
                        });
                    }
                    rgb.extend_from_slice(&plte[base..base + 3]);
                    if let (Some(t), Some(a_out)) = (&trns, &mut alpha) {
                        a_out.push(t.get(usize::from(idx)).copied().unwrap_or(255));
                    }
                }
                (ImageColorSpace::Rgb, rgb, alpha)
            }
            4 => {
                let mut gray = Vec::with_capacity(pixel_count);
                let mut alpha = Vec::with_capacity(pixel_count);
                for chunk in raw.as_chunks::<2>().0 {
                    gray.push(chunk[0]);
                    alpha.push(chunk[1]);
                }
                (ImageColorSpace::Gray, gray, Some(alpha))
            }
            6 => {
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                let mut alpha = Vec::with_capacity(pixel_count);
                for chunk in raw.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&chunk[..3]);
                    alpha.push(chunk[3]);
                }
                (ImageColorSpace::Rgb, rgb, Some(alpha))
            }
            _ => {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: "unsupported PNG color type".to_string(),
                });
            }
        };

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

fn unfilter_png_scanlines(
    image_id: ImageId,
    filtered: &[u8],
    height: usize,
    row_bytes: usize,
    bpp: usize,
) -> Result<Vec<u8>, PdfError> {
    let stride = row_bytes + 1;
    let mut out = vec![0u8; row_bytes * height];

    for y in 0..height {
        let src_row = &filtered[y * stride..(y + 1) * stride];
        let filter_type = src_row[0];
        let src = &src_row[1..];
        let dst_start = y * row_bytes;
        let (prev_rows, cur_rows) = out.split_at_mut(dst_start);
        let dst = &mut cur_rows[..row_bytes];
        let prev = if y > 0 {
            Some(&prev_rows[(y - 1) * row_bytes..y * row_bytes])
        } else {
            None
        };

        match filter_type {
            0 => dst.copy_from_slice(src),
            1 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { dst[i - bpp] } else { 0 };
                    dst[i] = src[i].wrapping_add(left);
                }
            }
            2 => {
                for i in 0..row_bytes {
                    let up = prev.map_or(0, |p| p[i]);
                    dst[i] = src[i].wrapping_add(up);
                }
            }
            3 => {
                for i in 0..row_bytes {
                    let left = if i >= bpp { dst[i - bpp] } else { 0 };
                    let up = prev.map_or(0, |p| p[i]);
                    let avg = ((u16::from(left) + u16::from(up)) / 2) as u8;
                    dst[i] = src[i].wrapping_add(avg);
                }
            }
            4 => {
                for i in 0..row_bytes {
                    let a = if i >= bpp { dst[i - bpp] } else { 0 };
                    let b = prev.map_or(0, |p| p[i]);
                    let c = if i >= bpp {
                        prev.map_or(0, |p| p[i - bpp])
                    } else {
                        0
                    };
                    dst[i] = src[i].wrapping_add(paeth_predictor(a, b, c));
                }
            }
            other => {
                return Err(PdfError::InvalidImage {
                    image_id: Some(image_id),
                    reason: format!("invalid PNG scanline filter type {other}"),
                });
            }
        }
    }

    Ok(out)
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
}
