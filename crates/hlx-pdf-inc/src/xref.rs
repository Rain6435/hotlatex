use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use pdf_writer::Ref;

use crate::error::PdfError;

/// Hard safety ceiling on incremental revisions when walking `/Prev` xref chains.
pub const MAX_REVISIONS: usize = 10_000;

/// Default zlib compression level for `/Type /XRef` streams.
const ZLIB_LEVEL: u8 = 6;

/// Hard ceiling (64 MiB) on a single decompressed `/Type /XRef` stream.
const MAX_XREF_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Summary of one `/Type /XRef` stream revision discovered by [`verify_xref_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrefRevisionInfo {
    /// Absolute byte offset of this `/Type /XRef` stream object from byte `0` of the PDF.
    pub xref_offset: u64,
    /// Indirect object number of this `/Type /XRef` stream object.
    pub xref_obj_id: i32,
    /// Trailer `/Size` value declared by this revision.
    pub size: i32,
    /// Byte offset of the previous revision's `/Type /XRef` stream (`None` for Revision 0).
    pub prev_offset: Option<u64>,
    /// Number of type-1 (in-use uncompressed) entries recorded in this revision.
    pub in_use_entries: usize,
    /// Number of type-0 (free) entries recorded in this revision.
    pub free_entries: usize,
}

/// Structural verification report returned by [`verify_xref_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrefChainReport {
    /// Total number of `/Type /XRef` revisions walked in the `/Prev` chain.
    pub revision_count: usize,
    /// Number of `%%EOF` markers found in the file.
    pub eof_marker_count: usize,
    /// Revision records ordered from newest (tail) to oldest (Revision 0).
    pub revisions: Vec<XrefRevisionInfo>,
    /// Number of unique live object IDs across all revisions in the chain.
    pub total_live_objects: usize,
}

/// Byte location and serialized size of a newly appended `/Type /XRef` stream object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct XrefEmitResult {
    /// Absolute byte offset of the `/Type /XRef` indirect object from byte `0` of the PDF.
    pub(crate) xref_abs_offset: u64,
    /// Serialized byte length of the `/Type /XRef` indirect object itself.
    pub(crate) xref_obj_bytes_len: usize,
}

/// Cross-reference entry emitted into a pure `/Type /XRef` stream (ISO 32000-2 §7.5.8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XrefEntry {
    /// Type 1: uncompressed top-level indirect object at an absolute byte offset.
    InUse { offset: u64, generation: u16 },
    /// Type 2: compressed object stored inside a `/Type /ObjStm` stream.
    Compressed { obj_stm_id: i32, index: u16 },
}

/// Parameters for emitting a single pure `/Type /XRef` stream and trailer.
pub(crate) struct XrefEmitParams {
    pub(crate) base_offset: u64,
    pub(crate) xref_ref: Ref,
    pub(crate) size: i32,
    pub(crate) catalog_ref: Ref,
    pub(crate) info_ref: Option<Ref>,
    pub(crate) prev_xref_offset: Option<u64>,
    pub(crate) doc_seed: [u8; 16],
    pub(crate) revision: u64,
    pub(crate) entries: BTreeMap<i32, XrefEntry>,
}

/// Appends a pure ISO 32000-2 §7.5.8 `/Type /XRef` stream object and `startxref`/`%%EOF` trailer
/// onto `patch_buf`.
///
/// Every type-1 entry offset in `params.entries` must be an **absolute** byte offset from byte `0`
/// of the complete PDF file.
pub(crate) fn append_xref_stream_and_trailer(
    patch_buf: &mut Vec<u8>,
    mut params: XrefEmitParams,
) -> Result<XrefEmitResult, PdfError> {
    let xref_abs_offset = params
        .base_offset
        .checked_add(patch_buf.len() as u64)
        .ok_or(PdfError::IntegerOverflow {
            context: "xref absolute byte offset",
        })?;

    params.entries.insert(
        params.xref_ref.get(),
        XrefEntry::InUse {
            offset: xref_abs_offset,
            generation: 0,
        },
    );

    let mut rows: Vec<(i32, u8, u64, u16)> = Vec::with_capacity(params.entries.len() + 1);
    if params.prev_xref_offset.is_none() {
        // Object 0 is the free-list head on Revision 0 (ISO 32000-2 §7.5.4).
        rows.push((0, 0, 0, 65535));
    }
    for (obj_id, entry) in params.entries {
        match entry {
            XrefEntry::InUse { offset, generation } => {
                rows.push((obj_id, 1, offset, generation));
            }
            XrefEntry::Compressed { obj_stm_id, index } => {
                rows.push((obj_id, 2, obj_stm_id as u64, index));
            }
        }
    }

    let max_field2 = rows
        .iter()
        .map(|&(_, _, field2, _)| field2)
        .max()
        .unwrap_or(xref_abs_offset);
    let offset_width: usize = if max_field2 <= u64::from(u32::MAX) {
        4
    } else {
        8
    };

    // Group contiguous object numbers into minimal `/Index` subsections.
    let mut index_pairs: Vec<(i32, i32)> = Vec::new();
    for &(obj_id, _, _, _) in &rows {
        if let Some((first, count)) = index_pairs.last_mut()
            && obj_id == first.saturating_add(*count)
        {
            *count = count.checked_add(1).ok_or(PdfError::IntegerOverflow {
                context: "xref /Index subsection count",
            })?;
            continue;
        }
        index_pairs.push((obj_id, 1));
    }

    let row_size = 1 + offset_width + 2;
    let mut raw_xref = Vec::with_capacity(rows.len() * row_size);
    for &(_, entry_type, field2, field3) in &rows {
        raw_xref.push(entry_type);
        let be = field2.to_be_bytes();
        raw_xref.extend_from_slice(&be[be.len() - offset_width..]);
        raw_xref.extend_from_slice(&field3.to_be_bytes());
    }

    let compressed_xref = compress_to_vec_zlib(&raw_xref, ZLIB_LEVEL);

    // Deterministic 16-byte revision hash for `/ID [<creation_id> <rev_hash>]`.
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hlx-pdf-inc:rev-id:v1");
    hasher.update(&params.doc_seed);
    hasher.update(&params.revision.to_le_bytes());
    hasher.update(&params.base_offset.to_le_bytes());
    hasher.update(patch_buf);
    hasher.update(&raw_xref);
    let rev_digest = hasher.finalize();
    let rev_hash_bytes = &rev_digest.as_bytes()[..16];

    let xref_start_in_patch = patch_buf.len();

    let mut header = String::with_capacity(256);
    let _ = writeln!(header, "{} 0 obj", params.xref_ref.get());
    header.push_str("<<");
    header.push_str("/Type /XRef");
    let _ = write!(header, "/Size {}", params.size);
    let _ = write!(header, "/Root {} 0 R", params.catalog_ref.get());
    if let Some(info_ref) = params.info_ref {
        let _ = write!(header, "/Info {} 0 R", info_ref.get());
    }
    if let Some(prev) = params.prev_xref_offset {
        let _ = write!(header, "/Prev {prev}");
    }
    header.push_str("/ID [<");
    write_hex(&mut header, &params.doc_seed);
    header.push_str("> <");
    write_hex(&mut header, rev_hash_bytes);
    header.push_str(">]");
    let _ = write!(header, "/W [1 {offset_width} 2]");
    header.push_str("/Index [");
    for (i, &(first, count)) in index_pairs.iter().enumerate() {
        if i > 0 {
            header.push(' ');
        }
        let _ = write!(header, "{first} {count}");
    }
    header.push(']');
    header.push_str("/Filter /FlateDecode");
    let _ = write!(header, "/Length {}", compressed_xref.len());
    header.push_str(">>\nstream\n");

    patch_buf.extend_from_slice(header.as_bytes());
    patch_buf.extend_from_slice(&compressed_xref);
    patch_buf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_obj_bytes_len = patch_buf.len() - xref_start_in_patch;

    let mut trailer = String::with_capacity(48);
    let _ = writeln!(trailer, "startxref\n{xref_abs_offset}\n%%EOF");
    patch_buf.extend_from_slice(trailer.as_bytes());

    Ok(XrefEmitResult {
        xref_abs_offset,
        xref_obj_bytes_len,
    })
}

/// Verifies a pure ISO 32000-2 `/Type /XRef` stream `/Prev` chain from tail to Revision 0.
///
/// Enforces:
/// - `%PDF-` header presence.
/// - Pure `/Type /XRef` streams (rejects classic ASCII `xref` tables).
/// - Cycle detection on `/Prev` offsets and a hard limit of [`MAX_REVISIONS`].
/// - Bounded zlib decompression of every xref stream.
/// - Exact byte-offset resolution: every type-1 entry must point to a valid `<id> <gen> obj` header.
pub fn verify_xref_chain(bytes: &[u8]) -> Result<XrefChainReport, PdfError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(PdfError::InvalidPdf {
            reason: "missing %PDF- header".to_string(),
        });
    }

    let eof_marker_count = count_subslice(bytes, b"%%EOF");
    if eof_marker_count == 0 {
        return Err(PdfError::InvalidPdf {
            reason: "missing %%EOF marker".to_string(),
        });
    }

    let tail_offset = find_last_startxref(bytes)?;
    let mut visited = BTreeSet::new();
    let mut revisions = Vec::new();
    let mut live_ids = BTreeSet::new();
    let mut current_offset = Some(tail_offset);

    while let Some(offset) = current_offset {
        if !visited.insert(offset) {
            return Err(PdfError::XrefCycleDetected { offset });
        }
        if revisions.len() >= MAX_REVISIONS {
            return Err(PdfError::MaxRevisionsExceeded { max: MAX_REVISIONS });
        }

        let info = parse_and_verify_xref_revision(bytes, offset, &mut live_ids)?;
        current_offset = info.prev_offset;
        revisions.push(info);
    }

    Ok(XrefChainReport {
        revision_count: revisions.len(),
        eof_marker_count,
        revisions,
        total_live_objects: live_ids.len(),
    })
}

fn parse_and_verify_xref_revision(
    bytes: &[u8],
    offset: u64,
    live_ids: &mut BTreeSet<i32>,
) -> Result<XrefRevisionInfo, PdfError> {
    let start = usize::try_from(offset).map_err(|_| PdfError::InvalidXref {
        reason: format!("xref offset {offset} does not fit in memory"),
    })?;
    if start >= bytes.len() {
        return Err(PdfError::InvalidXref {
            reason: format!("xref offset {offset} exceeds file length {}", bytes.len()),
        });
    }

    let slice = &bytes[start..];
    if start > 0 && !is_pdf_whitespace(bytes[start - 1]) {
        return Err(PdfError::InvalidXref {
            reason: format!("xref offset {offset} does not start on a token boundary"),
        });
    }
    if slice.starts_with(b"xref") && slice.get(4).is_some_and(|&b| is_pdf_whitespace(b)) {
        return Err(PdfError::InvalidXref {
            reason: format!("classic ASCII xref table encountered at offset {offset}"),
        });
    }

    let (xref_obj_id, xref_gen, after_header) =
        parse_obj_header(slice).ok_or_else(|| PdfError::InvalidXref {
            reason: format!("invalid indirect object header at xref offset {offset}"),
        })?;
    if xref_obj_id <= 0 {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "invalid indirect object number {xref_obj_id} for xref stream at offset {offset}"
            ),
        });
    }
    if xref_gen != 0 {
        return Err(PdfError::InvalidXref {
            reason: format!("expected generation 0 for xref stream object {xref_obj_id}"),
        });
    }

    let dict_start = skip_ws(slice, after_header);
    if !slice[dict_start..].starts_with(b"<<") {
        return Err(PdfError::InvalidXref {
            reason: format!("expected dictionary after xref object header at offset {offset}"),
        });
    }

    let (dict_entries, after_dict) = parse_simple_dict(slice, dict_start)?;

    match dict_entries.get("Type") {
        Some(DictValue::Name(name)) if name == "XRef" => {}
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("stream object at offset {offset} lacks /Type /XRef"),
            });
        }
    }

    let size = match dict_entries.get("Size") {
        Some(DictValue::Int(v)) if *v >= 0 => {
            i32::try_from(*v).map_err(|_| PdfError::InvalidXref {
                reason: format!("/Size {v} overflows i32"),
            })?
        }
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("xref stream at offset {offset} missing valid /Size"),
            });
        }
    };

    if !dict_entries.contains_key("Root") {
        return Err(PdfError::InvalidXref {
            reason: format!("xref stream at offset {offset} missing /Root"),
        });
    }

    let prev_offset = match dict_entries.get("Prev") {
        None => None,
        Some(DictValue::Int(v)) if *v >= 0 => Some(*v as u64),
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("xref stream at offset {offset} has invalid /Prev"),
            });
        }
    };

    let widths = match dict_entries.get("W") {
        Some(DictValue::IntArray(arr)) if arr.len() == 3 && arr.iter().all(|&v| v >= 0) => {
            let w0 = usize::try_from(arr[0]).map_err(|_| PdfError::InvalidXref {
                reason: "invalid /W[0]".to_string(),
            })?;
            let w1 = usize::try_from(arr[1]).map_err(|_| PdfError::InvalidXref {
                reason: "invalid /W[1]".to_string(),
            })?;
            let w2 = usize::try_from(arr[2]).map_err(|_| PdfError::InvalidXref {
                reason: "invalid /W[2]".to_string(),
            })?;
            if w0 > 8 || w1 > 8 || w2 > 8 {
                return Err(PdfError::InvalidXref {
                    reason: format!("unsupported /W field widths [{w0} {w1} {w2}]"),
                });
            }
            [w0, w1, w2]
        }
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("xref stream at offset {offset} missing valid /W [w0 w1 w2]"),
            });
        }
    };

    let index_pairs: Vec<(i32, usize)> = match dict_entries.get("Index") {
        None => vec![(0, size as usize)],
        Some(DictValue::IntArray(arr)) if !arr.is_empty() && arr.len().is_multiple_of(2) => {
            let mut pairs = Vec::with_capacity(arr.len() / 2);
            for chunk in arr.as_chunks::<2>().0 {
                let first = i32::try_from(chunk[0]).map_err(|_| PdfError::InvalidXref {
                    reason: "invalid /Index start object id".to_string(),
                })?;
                let count = usize::try_from(chunk[1]).map_err(|_| PdfError::InvalidXref {
                    reason: "invalid /Index subsection count".to_string(),
                })?;
                if first < 0 {
                    return Err(PdfError::InvalidXref {
                        reason: format!("negative /Index start object id {first}"),
                    });
                }
                pairs.push((first, count));
            }
            pairs
        }
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("xref stream at offset {offset} has invalid /Index"),
            });
        }
    };

    let declared_len = match dict_entries.get("Length") {
        Some(DictValue::Int(v)) if *v >= 0 => {
            usize::try_from(*v).map_err(|_| PdfError::InvalidXref {
                reason: "xref /Length does not fit in memory".to_string(),
            })?
        }
        _ => {
            return Err(PdfError::InvalidXref {
                reason: format!("xref stream at offset {offset} missing valid /Length"),
            });
        }
    };

    let stream_kw_pos = skip_ws(slice, after_dict);
    if !slice[stream_kw_pos..].starts_with(b"stream") {
        return Err(PdfError::InvalidXref {
            reason: format!("expected 'stream' keyword after xref dict at offset {offset}"),
        });
    }
    let mut data_start = stream_kw_pos + b"stream".len();
    if slice.get(data_start) == Some(&b'\r') && slice.get(data_start + 1) == Some(&b'\n') {
        data_start += 2;
    } else if slice.get(data_start) == Some(&b'\n') {
        data_start += 1;
    } else {
        return Err(PdfError::InvalidXref {
            reason: format!("missing EOL after 'stream' keyword at offset {offset}"),
        });
    }

    let data_end = data_start
        .checked_add(declared_len)
        .ok_or(PdfError::InvalidXref {
            reason: "xref stream length overflow".to_string(),
        })?;
    if data_end > slice.len() {
        return Err(PdfError::InvalidXref {
            reason: format!("truncated xref stream payload at offset {offset}"),
        });
    }
    let raw_stream_bytes = &slice[data_start..data_end];

    let after_stream = skip_ws(slice, data_end);
    if !slice[after_stream..].starts_with(b"endstream") {
        return Err(PdfError::InvalidXref {
            reason: format!("missing 'endstream' after xref stream at offset {offset}"),
        });
    }
    let after_endstream = skip_ws(slice, after_stream + b"endstream".len());
    if !slice[after_endstream..].starts_with(b"endobj") {
        return Err(PdfError::InvalidXref {
            reason: format!("missing 'endobj' after xref stream at offset {offset}"),
        });
    }

    let decoded = match dict_entries.get("Filter") {
        None => raw_stream_bytes.to_vec(),
        Some(DictValue::Name(name)) if name == "FlateDecode" => {
            decompress_to_vec_zlib_with_limit(raw_stream_bytes, MAX_XREF_DECOMPRESSED_BYTES)
                .map_err(|err| PdfError::StreamDecompressionFailed {
                    reason: format!("xref FlateDecode failed at offset {offset}: {err:?}"),
                })?
        }
        Some(other) => {
            return Err(PdfError::InvalidXref {
                reason: format!("unsupported xref /Filter {other:?}"),
            });
        }
    };

    let row_size = widths[0] + widths[1] + widths[2];
    if row_size == 0 {
        return Err(PdfError::InvalidXref {
            reason: "xref /W row size cannot be zero".to_string(),
        });
    }
    let expected_entries = index_pairs
        .iter()
        .try_fold(0usize, |acc, &(_, c)| acc.checked_add(c))
        .ok_or(PdfError::InvalidXref {
            reason: "xref entry count overflow".to_string(),
        })?;
    let expected_bytes = expected_entries
        .checked_mul(row_size)
        .ok_or(PdfError::InvalidXref {
            reason: "xref decoded byte length overflow".to_string(),
        })?;
    if decoded.len() != expected_bytes {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "xref decoded length {} does not match expected {expected_bytes}",
                decoded.len()
            ),
        });
    }

    let mut cursor = 0usize;
    let mut in_use_entries = 0usize;
    let mut free_entries = 0usize;

    for (first, count) in index_pairs {
        for i in 0..count {
            let obj_id = first
                .checked_add(i32::try_from(i).map_err(|_| PdfError::InvalidXref {
                    reason: "xref object id overflows i32".to_string(),
                })?)
                .ok_or(PdfError::InvalidXref {
                    reason: "xref object id overflows i32".to_string(),
                })?;

            let entry_type = if widths[0] == 0 {
                1u64
            } else {
                read_be_uint(&decoded[cursor..cursor + widths[0]])
            };
            let field2 = read_be_uint(&decoded[cursor + widths[0]..cursor + widths[0] + widths[1]]);
            let field3 = read_be_uint(&decoded[cursor + widths[0] + widths[1]..cursor + row_size]);
            cursor += row_size;

            match entry_type {
                0 => {
                    free_entries += 1;
                }
                1 => {
                    in_use_entries += 1;
                    let obj_offset =
                        usize::try_from(field2).map_err(|_| PdfError::InvalidXref {
                            reason: format!(
                                "object {obj_id} offset {field2} does not fit in memory"
                            ),
                        })?;
                    let expected_gen =
                        u16::try_from(field3).map_err(|_| PdfError::InvalidXref {
                            reason: format!("object {obj_id} generation {field3} out of range"),
                        })?;
                    if obj_id == xref_obj_id && field2 != offset {
                        return Err(PdfError::InvalidXref {
                            reason: format!(
                                "xref stream object {xref_obj_id} self-entry offset {field2} does not match stream offset {offset}"
                            ),
                        });
                    }
                    verify_object_header_at(bytes, obj_id, expected_gen, obj_offset)?;
                    live_ids.insert(obj_id);
                }
                2 => {
                    in_use_entries += 1;
                    live_ids.insert(obj_id);
                }
                other => {
                    return Err(PdfError::InvalidXref {
                        reason: format!("unknown xref entry type {other} for object {obj_id}"),
                    });
                }
            }
        }
    }

    Ok(XrefRevisionInfo {
        xref_offset: offset,
        xref_obj_id,
        size,
        prev_offset,
        in_use_entries,
        free_entries,
    })
}

fn verify_object_header_at(
    bytes: &[u8],
    expected_id: i32,
    expected_gen: u16,
    obj_offset: usize,
) -> Result<(), PdfError> {
    if obj_offset >= bytes.len() {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "object {expected_id} {expected_gen} offset {obj_offset} exceeds file length {}",
                bytes.len()
            ),
        });
    }
    let slice = &bytes[obj_offset..];
    if obj_offset > 0 && !is_pdf_whitespace(bytes[obj_offset - 1]) {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "object {expected_id} {expected_gen} offset {obj_offset} does not start on a token boundary"
            ),
        });
    }
    let Some((actual_id, actual_gen, after_pos)) = parse_obj_header(slice) else {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "object {expected_id} {expected_gen} at offset {obj_offset} does not start with 'N G obj'"
            ),
        });
    };
    if actual_id != expected_id || actual_gen != expected_gen {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "offset {obj_offset} holds '{actual_id} {actual_gen} obj', expected '{expected_id} {expected_gen} obj'"
            ),
        });
    }
    if let Some(&next) = slice.get(after_pos)
        && !is_pdf_whitespace(next)
        && !is_pdf_delimiter(next)
    {
        return Err(PdfError::InvalidXref {
            reason: format!(
                "object header '{expected_id} {expected_gen} obj' at offset {obj_offset} not delimited"
            ),
        });
    }
    Ok(())
}

fn find_last_startxref(bytes: &[u8]) -> Result<u64, PdfError> {
    let needle = b"startxref";
    let start = bytes
        .windows(needle.len())
        .rposition(|w| w == needle)
        .ok_or_else(|| PdfError::InvalidXref {
            reason: "missing startxref marker".to_string(),
        })?;
    let mut pos = skip_ws(bytes, start + needle.len());
    let num_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == num_start {
        return Err(PdfError::InvalidXref {
            reason: "startxref missing byte offset".to_string(),
        });
    }
    let num_str =
        std::str::from_utf8(&bytes[num_start..pos]).map_err(|_| PdfError::InvalidXref {
            reason: "startxref offset is not valid UTF-8".to_string(),
        })?;
    num_str.parse::<u64>().map_err(|_| PdfError::InvalidXref {
        reason: format!("invalid startxref offset '{num_str}'"),
    })
}

fn parse_obj_header(slice: &[u8]) -> Option<(i32, u16, usize)> {
    let mut pos = 0usize;
    let id_start = pos;
    while pos < slice.len() && slice[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == id_start {
        return None;
    }
    let id = std::str::from_utf8(&slice[id_start..pos])
        .ok()?
        .parse::<i32>()
        .ok()?;

    let ws1 = skip_ws(slice, pos);
    if ws1 == pos {
        return None;
    }
    pos = ws1;

    let gen_start = pos;
    while pos < slice.len() && slice[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == gen_start {
        return None;
    }
    let generation = std::str::from_utf8(&slice[gen_start..pos])
        .ok()?
        .parse::<u16>()
        .ok()?;

    let ws2 = skip_ws(slice, pos);
    if ws2 == pos {
        return None;
    }
    if !slice[ws2..].starts_with(b"obj") {
        return None;
    }
    let after = ws2 + 3;
    if let Some(&b) = slice.get(after)
        && !is_pdf_whitespace(b)
        && !is_pdf_delimiter(b)
    {
        return None;
    }
    Some((id, generation, after))
}

#[derive(Debug, Clone)]
enum DictValue {
    Name(String),
    Int(i64),
    IntArray(Vec<i64>),
    Other,
}

fn parse_simple_dict(
    slice: &[u8],
    dict_start: usize,
) -> Result<(BTreeMap<String, DictValue>, usize), PdfError> {
    let mut pos = dict_start + 2; // skip `<<`
    let mut map = BTreeMap::new();

    loop {
        pos = skip_ws(slice, pos);
        if pos >= slice.len() {
            return Err(PdfError::InvalidXref {
                reason: "unterminated xref dictionary".to_string(),
            });
        }
        if slice[pos..].starts_with(b">>") {
            return Ok((map, pos + 2));
        }
        if slice[pos] != b'/' {
            return Err(PdfError::InvalidXref {
                reason: format!("expected dictionary key name at relative offset {pos}"),
            });
        }
        let (key, after_key) = parse_name(slice, pos)?;
        pos = skip_ws(slice, after_key);
        let (val, after_val) = parse_dict_value(slice, pos)?;
        map.insert(key, val);
        pos = after_val;
    }
}

fn parse_name(slice: &[u8], start: usize) -> Result<(String, usize), PdfError> {
    let mut pos = start + 1; // skip `/`
    let name_start = pos;
    while pos < slice.len() && !is_pdf_whitespace(slice[pos]) && !is_pdf_delimiter(slice[pos]) {
        pos += 1;
    }
    let raw = std::str::from_utf8(&slice[name_start..pos]).map_err(|_| PdfError::InvalidXref {
        reason: "invalid UTF-8 in PDF name".to_string(),
    })?;
    Ok((raw.to_string(), pos))
}

fn parse_dict_value(slice: &[u8], start: usize) -> Result<(DictValue, usize), PdfError> {
    if start >= slice.len() {
        return Err(PdfError::InvalidXref {
            reason: "unexpected EOF while parsing xref dictionary value".to_string(),
        });
    }
    match slice[start] {
        b'/' => {
            let (name, end) = parse_name(slice, start)?;
            Ok((DictValue::Name(name), end))
        }
        b'[' => {
            let mut pos = start + 1;
            let mut ints = Vec::new();
            let mut all_ints = true;
            loop {
                pos = skip_ws(slice, pos);
                if pos >= slice.len() {
                    return Err(PdfError::InvalidXref {
                        reason: "unterminated array in xref dictionary".to_string(),
                    });
                }
                if slice[pos] == b']' {
                    pos += 1;
                    break;
                }
                if slice[pos] == b'<' {
                    all_ints = false;
                    pos = skip_hex_or_dict(slice, pos)?;
                } else if slice[pos] == b'(' {
                    all_ints = false;
                    pos = skip_literal_string(slice, pos)?;
                } else if slice[pos] == b'-' || slice[pos] == b'+' || slice[pos].is_ascii_digit() {
                    let (v, end) = parse_i64(slice, pos)?;
                    ints.push(v);
                    pos = end;
                } else {
                    all_ints = false;
                    while pos < slice.len() && !is_pdf_whitespace(slice[pos]) && slice[pos] != b']'
                    {
                        pos += 1;
                    }
                }
            }
            if all_ints {
                Ok((DictValue::IntArray(ints), pos))
            } else {
                Ok((DictValue::Other, pos))
            }
        }
        b'<' => {
            let end = skip_hex_or_dict(slice, start)?;
            Ok((DictValue::Other, end))
        }
        b'(' => {
            let end = skip_literal_string(slice, start)?;
            Ok((DictValue::Other, end))
        }
        b'-' | b'+' | b'0'..=b'9' => {
            let (v1, end1) = parse_i64(slice, start)?;
            // Check for indirect reference `N G R`.
            let ws1 = skip_ws(slice, end1);
            if ws1 > end1
                && slice.get(ws1).is_some_and(u8::is_ascii_digit)
                && let Ok((_, end2)) = parse_i64(slice, ws1)
            {
                let ws2 = skip_ws(slice, end2);
                if ws2 > end2
                    && slice.get(ws2) == Some(&b'R')
                    && slice
                        .get(ws2 + 1)
                        .is_none_or(|&b| is_pdf_whitespace(b) || is_pdf_delimiter(b))
                {
                    return Ok((DictValue::Other, ws2 + 1));
                }
            }
            Ok((DictValue::Int(v1), end1))
        }
        _ => {
            let mut pos = start;
            while pos < slice.len()
                && !is_pdf_whitespace(slice[pos])
                && !is_pdf_delimiter(slice[pos])
            {
                pos += 1;
            }
            Ok((DictValue::Other, pos))
        }
    }
}

fn parse_i64(slice: &[u8], start: usize) -> Result<(i64, usize), PdfError> {
    let mut pos = start;
    if slice.get(pos).is_some_and(|&b| b == b'-' || b == b'+') {
        pos += 1;
    }
    let digits_start = pos;
    while pos < slice.len() && slice[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == digits_start {
        return Err(PdfError::InvalidXref {
            reason: format!("expected integer at relative offset {start}"),
        });
    }
    let s = std::str::from_utf8(&slice[start..pos]).map_err(|_| PdfError::InvalidXref {
        reason: "invalid UTF-8 in integer".to_string(),
    })?;
    let val = s.parse::<i64>().map_err(|_| PdfError::InvalidXref {
        reason: format!("invalid integer '{s}'"),
    })?;
    Ok((val, pos))
}

fn skip_hex_or_dict(slice: &[u8], start: usize) -> Result<usize, PdfError> {
    if slice[start..].starts_with(b"<<") {
        let mut depth = 1usize;
        let mut pos = start + 2;
        while pos < slice.len() && depth > 0 {
            if slice[pos..].starts_with(b"<<") {
                depth += 1;
                pos += 2;
            } else if slice[pos..].starts_with(b">>") {
                depth -= 1;
                pos += 2;
            } else {
                pos += 1;
            }
        }
        if depth != 0 {
            return Err(PdfError::InvalidXref {
                reason: "unterminated nested dictionary in xref dict".to_string(),
            });
        }
        return Ok(pos);
    }
    let mut pos = start + 1;
    while pos < slice.len() && slice[pos] != b'>' {
        pos += 1;
    }
    if pos >= slice.len() {
        return Err(PdfError::InvalidXref {
            reason: "unterminated hex string in xref dict".to_string(),
        });
    }
    Ok(pos + 1)
}

fn skip_literal_string(slice: &[u8], start: usize) -> Result<usize, PdfError> {
    let mut depth = 1usize;
    let mut pos = start + 1;
    while pos < slice.len() && depth > 0 {
        match slice[pos] {
            b'\\' => pos += 2,
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth -= 1;
                pos += 1;
            }
            _ => pos += 1,
        }
    }
    if depth != 0 {
        return Err(PdfError::InvalidXref {
            reason: "unterminated literal string in xref dict".to_string(),
        });
    }
    Ok(pos)
}

fn read_be_uint(bytes: &[u8]) -> u64 {
    let mut acc = 0u64;
    for &b in bytes {
        acc = (acc << 8) | u64::from(b);
    }
    acc
}

fn count_subslice(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

fn write_hex(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
}

fn skip_ws(slice: &[u8], mut pos: usize) -> usize {
    while let Some(&b) = slice.get(pos) {
        if is_pdf_whitespace(b) {
            pos += 1;
        } else if b == b'%' {
            while let Some(&c) = slice.get(pos) {
                pos += 1;
                if c == b'\n' || c == b'\r' {
                    break;
                }
            }
        } else {
            break;
        }
    }
    pos
}

#[inline]
fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, b'\0' | b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

#[inline]
fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}
