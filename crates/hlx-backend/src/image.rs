use hlx_scene::{ContentHash, ImageDescriptor, ImageFormat, ImageId, ResourceRegistry, Size};
use hlx_vfs::{FileId, VfsRead};

/// Parses image format and pixel dimensions from PNG or JPEG header bytes without panicking.
#[must_use]
pub fn parse_image_header(bytes: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    if let Some((w, h)) = parse_png_dimensions(bytes) {
        return Some((ImageFormat::Png, w, h));
    }
    if let Some((w, h)) = parse_jpeg_dimensions(bytes) {
        return Some((ImageFormat::Jpeg, w, h));
    }
    None
}

fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 {
        return None;
    }
    if bytes.get(0..8)? != PNG_SIG {
        return None;
    }
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        // Skip fill 0xFF bytes.
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;

        // Standalone markers without length.
        if marker == 0xD9 || marker == 0xDA {
            return None; // EOI or SOS before SOF
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }

        let len_bytes: [u8; 2] = bytes.get(i..i + 2)?.try_into().ok()?;
        let seg_len = usize::from(u16::from_be_bytes(len_bytes));
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }

        // SOF0 (baseline), SOF1 (extended), SOF2 (progressive).
        if matches!(marker, 0xC0..=0xC2) {
            if seg_len < 7 {
                return None;
            }
            let h_bytes: [u8; 2] = bytes.get(i + 3..i + 5)?.try_into().ok()?;
            let w_bytes: [u8; 2] = bytes.get(i + 5..i + 7)?.try_into().ok()?;
            let height = u32::from(u16::from_be_bytes(h_bytes));
            let width = u32::from(u16::from_be_bytes(w_bytes));
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height));
        }

        i += seg_len;
    }
    None
}

/// Resolves an `\includegraphics` path against `base_file`'s directory in `vfs`, checking the
/// literal path as well as `.png`, `.jpg`, and `.jpeg` extensions.
pub(crate) fn resolve_image_in_vfs(
    vfs: &impl VfsRead,
    base_file: FileId,
    raw_path: &str,
) -> Option<(FileId, ImageFormat, u32, u32, ContentHash)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }

    let base_dir = vfs
        .path(base_file)
        .ok()
        .and_then(|p| p.rsplit_once('/').map(|(dir, _)| dir))
        .unwrap_or("");

    let candidates: Vec<String> = if trimmed.starts_with('/') || base_dir.is_empty() {
        vec![
            trimmed.to_owned(),
            format!("{trimmed}.png"),
            format!("{trimmed}.jpg"),
            format!("{trimmed}.jpeg"),
        ]
    } else {
        vec![
            format!("{base_dir}/{trimmed}"),
            format!("{base_dir}/{trimmed}.png"),
            format!("{base_dir}/{trimmed}.jpg"),
            format!("{base_dir}/{trimmed}.jpeg"),
            trimmed.to_owned(),
            format!("{trimmed}.png"),
            format!("{trimmed}.jpg"),
            format!("{trimmed}.jpeg"),
        ]
    };

    for cand in candidates {
        if let Ok(Some(fid)) = vfs.file_id(&cand)
            && let Ok(resolved) = vfs.read(fid)
            && let Some((format, w, h)) = parse_image_header(&resolved.bytes)
        {
            return Some((fid, format, w, h, resolved.hash));
        }
    }
    None
}

/// Registers an image resolved from the VFS inside `resources`.
pub(crate) fn register_resolved_image(
    resources: &mut ResourceRegistry,
    format: ImageFormat,
    width_px: u32,
    height_px: u32,
    content_hash: ContentHash,
) -> Option<ImageId> {
    let desc = ImageDescriptor {
        format,
        intrinsic_size: Size {
            width: f64::from(width_px),
            height: f64::from(height_px),
        },
        content_hash,
    };
    resources.register_image(desc).ok()
}
