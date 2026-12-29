#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use hayro_syntax::Pdf as HayroPdf;
use hayro_syntax::content::ops::TypedInstruction;
use hlx_pdf_inc::{
    ComplianceIssueKind, DocumentMetadata, ExportConfig, ExportProfile, IncrementalPdfSession,
    PdfDate, PdfError, PdfVersion, compact_export, verify_xref_chain,
};
use hlx_scene::{
    BlendMode, Color, Compositing, ContentHash, DocumentScene, FillRule, FillStyle, FontDescriptor,
    FontId, FontStyle, GlyphRun, GroupItem, ImageDescriptor, ImageFormat, ImageId, ImageItem,
    ItemId, LinkAnnotation, LinkBorder, LinkTarget, PageScene, PathCmd, PathItem, Point,
    PositionedGlyph, Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId, StrokeStyle,
    StructTag, Transform2D, diff_documents,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::decompress_to_vec_zlib;
use ttf_parser::Face;

// ---------------------------------------------------------------------------
// Test helpers & deterministic synthetic font/image generators
// ---------------------------------------------------------------------------

fn temp_pdf_path(label: &str) -> std::path::PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "hlx_t07_{}_{}_{}.pdf",
        label,
        std::process::id(),
        id
    ))
}

fn count_eof_markers(pdf_bytes: &[u8]) -> usize {
    pdf_bytes.windows(5).filter(|w| *w == b"%%EOF").count()
}

fn assert_qpdf_check(pdf_bytes: &[u8], label: &str) {
    let path = temp_pdf_path(label);
    std::fs::write(&path, pdf_bytes).unwrap();
    let output = Command::new("qpdf")
        .arg("--check")
        .arg(&path)
        .output()
        .expect("qpdf must be installed for T07 verification");
    let _ = std::fs::remove_file(&path);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "qpdf --check failed for {label} (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        stderr.trim().is_empty(),
        "qpdf --check emitted warnings for {label}:\n{stderr}"
    );
    assert!(
        !stdout.to_lowercase().contains("warning"),
        "qpdf --check reported warning in stdout for {label}:\n{stdout}"
    );
}

fn expand_qdf(pdf_bytes: &[u8], label: &str) -> Vec<u8> {
    let in_path = temp_pdf_path(&format!("{label}_in"));
    let out_path = temp_pdf_path(&format!("{label}_qdf"));
    std::fs::write(&in_path, pdf_bytes).unwrap();
    let output = Command::new("qpdf")
        .args(["--qdf", "--object-streams=disable"])
        .arg(&in_path)
        .arg(&out_path)
        .output()
        .expect("qpdf --qdf must succeed");
    let _ = std::fs::remove_file(&in_path);
    assert!(
        output.status.success(),
        "qpdf --qdf failed for {label}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expanded = std::fs::read(&out_path).unwrap();
    let _ = std::fs::remove_file(&out_path);
    expanded
}

fn run_pdftotext(pdf_bytes: &[u8], label: &str) -> Option<String> {
    let in_path = temp_pdf_path(&format!("{label}_txt"));
    std::fs::write(&in_path, pdf_bytes).unwrap();
    let output = match Command::new("pdftotext").arg(&in_path).arg("-").output() {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = std::fs::remove_file(&in_path);
            return None;
        }
        Err(err) => {
            let _ = std::fs::remove_file(&in_path);
            panic!("failed to execute pdftotext for {label}: {err}");
        }
    };
    let _ = std::fs::remove_file(&in_path);
    assert!(
        output.status.success(),
        "pdftotext failed for {label}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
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

/// Builds a synthetic TrueType font with `glyph_count` real non-empty `glyf` outlines so
/// subsetting shows a dramatic size reduction without relying on external OS assets.
struct LargeTtfBuilder {
    postscript_name: String,
    glyph_count: u16,
    glyph_widths: Vec<u16>,
    bmp_mappings: Vec<(u16, u16)>,
    smp_mappings: Vec<(u32, u16)>,
}

impl LargeTtfBuilder {
    fn with_glyphs(ps_name: &str, glyph_count: u16) -> Self {
        assert!(glyph_count >= 128);
        let mut glyph_widths = Vec::with_capacity(glyph_count as usize);
        for gid in 0..glyph_count {
            let w = match gid {
                0 => 500,
                1 => 250, // space
                _ => 480 + (gid % 7) * 30,
            };
            glyph_widths.push(w);
        }

        // Map printable ASCII 0x20..=0x7E to GIDs 1..=95.
        let mut bmp_mappings = Vec::new();
        for (i, ch) in (0x20u16..=0x7Eu16).enumerate() {
            bmp_mappings.push((ch, (i + 1) as u16));
        }
        // Ligatures & math symbols.
        bmp_mappings.push((0xFB01, 100)); // fi
        bmp_mappings.push((0xFB02, 101)); // fl
        bmp_mappings.push((0xFB03, 102)); // ffi
        bmp_mappings.push((0x03BB, 103)); // λ
        bmp_mappings.push((0x2211, 104)); // ∑
        bmp_mappings.push((0x222B, 105)); // ∫

        // SMP math italic small a.
        let smp_mappings = vec![(0x1D44E, 106)]; // 𝑎

        Self {
            postscript_name: ps_name.to_string(),
            glyph_count,
            glyph_widths,
            bmp_mappings,
            smp_mappings,
        }
    }

    fn glyph_for_char(&self, ch: char) -> u16 {
        let cp = ch as u32;
        if let Some(&(_, gid)) = self.bmp_mappings.iter().find(|&&(c, _)| u32::from(c) == cp) {
            return gid;
        }
        if let Some(&(_, gid)) = self.smp_mappings.iter().find(|&&(c, _)| c == cp) {
            return gid;
        }
        1
    }

    fn build(&self) -> Vec<u8> {
        let num_glyphs = self.glyph_count;
        let units_per_em: u16 = 1000;
        let ascender: i16 = 800;
        let descender: i16 = -200;
        let cap_height: i16 = 700;

        // Build non-empty simple triangle/quad glyph outlines for every glyph so the raw font is
        // genuinely large (e.g., ~80–120 KB for 1,200 glyphs).
        let mut glyf = Vec::new();
        let mut loca_offsets = Vec::with_capacity(num_glyphs as usize + 1);
        for gid in 0..num_glyphs {
            loca_offsets.push(glyf.len() as u32);
            let mut g = Vec::with_capacity(64);
            let w = self.glyph_widths[gid as usize] as i16;
            // Simple glyph header: 1 contour, bbox.
            g.extend_from_slice(&1i16.to_be_bytes());
            g.extend_from_slice(&0i16.to_be_bytes());
            g.extend_from_slice(&0i16.to_be_bytes());
            g.extend_from_slice(&w.to_be_bytes());
            g.extend_from_slice(&700i16.to_be_bytes());
            // endPtsOfContours[0] = 3 (4 points).
            g.extend_from_slice(&3u16.to_be_bytes());
            // instructionLength = 0.
            g.extend_from_slice(&0u16.to_be_bytes());
            // flags: 4 on-curve points with 2-byte deltas (simple, unambiguous).
            g.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
            // x-coordinates (deltas).
            let dx = (w - 40).max(100);
            g.extend_from_slice(&20i16.to_be_bytes());
            g.extend_from_slice(&dx.to_be_bytes());
            g.extend_from_slice(&0i16.to_be_bytes());
            g.extend_from_slice(&(-dx).to_be_bytes());
            // y-coordinates (deltas).
            let h = 500 + ((gid % 5) as i16) * 40;
            g.extend_from_slice(&0i16.to_be_bytes());
            g.extend_from_slice(&0i16.to_be_bytes());
            g.extend_from_slice(&h.to_be_bytes());
            g.extend_from_slice(&0i16.to_be_bytes());
            // Pad each glyph to 4-byte boundary.
            while g.len() % 4 != 0 {
                g.push(0);
            }
            glyf.extend_from_slice(&g);
        }
        loca_offsets.push(glyf.len() as u32);

        let use_long_loca = loca_offsets.last().copied().unwrap_or(0) > 0xFFFF * 2;
        let mut loca = Vec::new();
        for off in loca_offsets {
            if use_long_loca {
                loca.extend_from_slice(&off.to_be_bytes());
            } else {
                loca.extend_from_slice(&((off / 2) as u16).to_be_bytes());
            }
        }

        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&units_per_em.to_be_bytes());
        head[36..38].copy_from_slice(&0i16.to_be_bytes());
        head[38..40].copy_from_slice(&descender.to_be_bytes());
        head[40..42].copy_from_slice(&900i16.to_be_bytes());
        head[42..44].copy_from_slice(&ascender.to_be_bytes());
        head[50..52].copy_from_slice(&(i16::from(use_long_loca)).to_be_bytes());
        tables.push((*b"head", head));

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&ascender.to_be_bytes());
        hhea[6..8].copy_from_slice(&descender.to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"hhea", hhea));

        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        maxp[6..8].copy_from_slice(&4u16.to_be_bytes()); // maxPoints
        maxp[8..10].copy_from_slice(&1u16.to_be_bytes()); // maxContours
        tables.push((*b"maxp", maxp));

        let mut hmtx = Vec::with_capacity(self.glyph_widths.len() * 4);
        for &w in &self.glyph_widths {
            hmtx.extend_from_slice(&w.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }
        tables.push((*b"hmtx", hmtx));
        tables.push((*b"loca", loca));
        tables.push((*b"glyf", glyf));

        let mut os2 = vec![0u8; 96];
        os2[0..2].copy_from_slice(&4u16.to_be_bytes());
        os2[68..70].copy_from_slice(&ascender.to_be_bytes());
        os2[70..72].copy_from_slice(&descender.to_be_bytes());
        os2[88..90].copy_from_slice(&cap_height.to_be_bytes());
        tables.push((*b"OS/2", os2));

        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
        tables.push((*b"post", post));

        let mut ps_utf16 = Vec::new();
        for unit in self.postscript_name.encode_utf16() {
            ps_utf16.extend_from_slice(&unit.to_be_bytes());
        }
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&18u16.to_be_bytes());
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&6u16.to_be_bytes());
        name.extend_from_slice(&(ps_utf16.len() as u16).to_be_bytes());
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&ps_utf16);
        tables.push((*b"name", name));

        tables.push((*b"cmap", self.build_cmap()));
        tables.sort_by_key(|(tag, _)| *tag);

        let num_tables = tables.len() as u16;
        let header_size = 12 + tables.len() * 16;
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&num_tables.to_be_bytes());
        let search_range = (num_tables.next_power_of_two() / 2) * 16;
        let entry_selector = (num_tables.next_power_of_two() / 2).trailing_zeros() as u16;
        let range_shift = num_tables * 16 - search_range;
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());

        let mut offset = header_size;
        let mut body = Vec::new();
        for (tag, data) in &tables {
            let len = data.len();
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(len as u32).to_be_bytes());
            body.extend_from_slice(data);
            let pad = (4 - (len % 4)) % 4;
            body.extend(std::iter::repeat_n(0u8, pad));
            offset += len + pad;
        }
        out.extend_from_slice(&body);
        out
    }

    fn build_cmap(&self) -> Vec<u8> {
        let mut fmt4_entries = self.bmp_mappings.clone();
        fmt4_entries.sort_by_key(|&(cp, _)| cp);
        let seg_count = fmt4_entries.len() + 1;
        let seg_count_x2 = (seg_count * 2) as u16;
        let fmt4_len = 14 + 2 + seg_count * 8;
        let mut fmt4 = Vec::with_capacity(fmt4_len);
        fmt4.extend_from_slice(&4u16.to_be_bytes());
        fmt4.extend_from_slice(&(fmt4_len as u16).to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        fmt4.extend_from_slice(&seg_count_x2.to_be_bytes());
        let search_range = (seg_count.next_power_of_two() / 2) * 2;
        fmt4.extend_from_slice(&(search_range as u16).to_be_bytes());
        let entry_selector = (seg_count.next_power_of_two() / 2).trailing_zeros() as u16;
        fmt4.extend_from_slice(&entry_selector.to_be_bytes());
        let range_shift = seg_count_x2 - search_range as u16;
        fmt4.extend_from_slice(&range_shift.to_be_bytes());
        for &(cp, _) in &fmt4_entries {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        for &(cp, _) in &fmt4_entries {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        for &(cp, gid) in &fmt4_entries {
            let delta = gid.wrapping_sub(cp) as i16;
            fmt4.extend_from_slice(&delta.to_be_bytes());
        }
        fmt4.extend_from_slice(&1i16.to_be_bytes());
        for _ in 0..seg_count {
            fmt4.extend_from_slice(&0u16.to_be_bytes());
        }

        let mut all_fmt12: Vec<(u32, u16)> = self
            .bmp_mappings
            .iter()
            .map(|&(cp, gid)| (u32::from(cp), gid))
            .chain(self.smp_mappings.iter().copied())
            .collect();
        all_fmt12.sort_by_key(|&(cp, _)| cp);

        let fmt4_offset = 4u32 + 16;
        let fmt12_offset = fmt4_offset + fmt4.len() as u32;
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&2u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&fmt4_offset.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&10u16.to_be_bytes());
        cmap.extend_from_slice(&fmt12_offset.to_be_bytes());
        cmap.extend_from_slice(&fmt4);

        let fmt12_len = 16 + all_fmt12.len() * 12;
        cmap.extend_from_slice(&12u16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&(fmt12_len as u32).to_be_bytes());
        cmap.extend_from_slice(&0u32.to_be_bytes());
        cmap.extend_from_slice(&(all_fmt12.len() as u32).to_be_bytes());
        for &(cp, gid) in &all_fmt12 {
            cmap.extend_from_slice(&cp.to_be_bytes());
            cmap.extend_from_slice(&cp.to_be_bytes());
            cmap.extend_from_slice(&u32::from(gid).to_be_bytes());
        }
        cmap
    }
}

fn png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&0u32.to_be_bytes());
}

fn make_rgb_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);

    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0); // filter type 0
        for x in 0..width {
            raw.push((x as u8).wrapping_mul(37).wrapping_add(seed));
            raw.push((y as u8).wrapping_mul(53).wrapping_add(seed));
            raw.push(((x + y) as u8).wrapping_mul(17));
        }
    }
    let idat = compress_to_vec_zlib(&raw, 6);
    png_chunk(&mut out, b"IDAT", &idat);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

#[allow(clippy::too_many_arguments)]
fn make_glyph_run_item(
    id: u64,
    font_id: FontId,
    x: f64,
    y: f64,
    font_size_pt: f32,
    color: Color,
    tag: Option<StructTag>,
    glyphs: Vec<PositionedGlyph>,
) -> SceneItem {
    let width: f64 = glyphs.iter().map(|g| f64::from(g.x_advance)).sum();
    SceneItem::new(
        ItemId::from_raw(id),
        Rect::new(
            x,
            y - f64::from(font_size_pt),
            width.max(1.0),
            f64::from(font_size_pt) * 1.2,
        )
        .unwrap(),
        SpanId::from_raw(id),
        tag,
        SceneKind::GlyphRun(GlyphRun {
            font: font_id,
            font_size_pt,
            color,
            origin: Point { x, y },
            glyphs,
        }),
    )
    .unwrap()
}

fn make_text_glyphs(font: &LargeTtfBuilder, text: &str, font_size: f32) -> Vec<PositionedGlyph> {
    text.chars()
        .map(|ch| {
            let gid = font.glyph_for_char(ch);
            let adv = (f32::from(font.glyph_widths[gid as usize]) / 1000.0) * font_size;
            PositionedGlyph {
                glyph_id: u32::from(gid),
                x_advance: adv,
                x_offset: 0.0,
                y_offset: 0.0,
                unicode_cluster: ch.to_string(),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn make_rect_path_item(
    id: u64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    fill: Option<Color>,
    stroke: Option<Color>,
    tag: Option<StructTag>,
) -> SceneItem {
    let cmds = vec![
        PathCmd::MoveTo(Point { x, y }),
        PathCmd::LineTo(Point { x: x + w, y }),
        PathCmd::LineTo(Point { x: x + w, y: y + h }),
        PathCmd::LineTo(Point { x, y: y + h }),
        PathCmd::Close,
    ];
    SceneItem::new(
        ItemId::from_raw(id),
        Rect::new(x, y, w, h).unwrap(),
        SpanId::from_raw(id),
        tag,
        SceneKind::Path(PathItem {
            commands: cmds,
            fill: fill.map(|color| FillStyle {
                color,
                rule: FillRule::NonZero,
            }),
            stroke: stroke.map(|color| StrokeStyle::solid(color, 1.0).unwrap()),
        }),
    )
    .unwrap()
}

fn sample_metadata(title: &str) -> DocumentMetadata {
    DocumentMetadata {
        title: Some(title.to_string()),
        author: Some("Ada Lovelace".to_string()),
        subject: Some("Hot-Reloading LaTeX Compliance Verification".to_string()),
        keywords: vec![
            "latex".to_string(),
            "pdf-2.0".to_string(),
            "hotlatex".to_string(),
        ],
        language: "en-US".to_string(),
        creator: "hotlatex".to_string(),
        creation_date: Some(PdfDate::utc(2026, 12, 25, 12, 0, 0).unwrap()),
        mod_date: Some(PdfDate::new(2026, 12, 25, 14, 30, 0, -480).unwrap()),
    }
}

fn parse_tounicode_cmap(cmap_text: &str) -> BTreeMap<u16, String> {
    let mut map = BTreeMap::new();
    let mut in_bfchar = false;
    for line in cmap_text.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with("beginbfchar") {
            in_bfchar = true;
            continue;
        }
        if trimmed == "endbfchar" {
            in_bfchar = false;
            continue;
        }
        if !in_bfchar {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(src), Some(dst)) = (parts.next(), parts.next()) else {
            continue;
        };
        let src_hex = src.trim_start_matches('<').trim_end_matches('>');
        let dst_hex = dst.trim_start_matches('<').trim_end_matches('>');
        let gid = u16::from_str_radix(src_hex, 16).unwrap();
        let mut units = Vec::new();
        let mut i = 0;
        while i + 4 <= dst_hex.len() {
            units.push(u16::from_str_radix(&dst_hex[i..i + 4], 16).unwrap());
            i += 4;
        }
        let decoded = String::from_utf16(&units).unwrap();
        map.insert(gid, decoded);
    }
    map
}

/// Extracts all streams in an expanded QDF PDF as `(header_dict, raw_stream_bytes)`.
fn extract_qdf_streams(qdf: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = qdf[pos..].windows(6).position(|w| w == b"stream") {
        let kw_pos = pos + rel;
        // Require `stream\n` or `stream\r\n` and not `endstream`.
        if kw_pos >= 3 && &qdf[kw_pos - 3..kw_pos] == b"end" {
            pos = kw_pos + 6;
            continue;
        }
        let data_start =
            if qdf.get(kw_pos + 6) == Some(&b'\r') && qdf.get(kw_pos + 7) == Some(&b'\n') {
                kw_pos + 8
            } else if qdf.get(kw_pos + 6) == Some(&b'\n') {
                kw_pos + 7
            } else {
                pos = kw_pos + 6;
                continue;
            };
        let Some(end_rel) = qdf[data_start..].windows(9).position(|w| w == b"endstream") else {
            break;
        };
        let mut data_end = data_start + end_rel;
        if data_end > data_start && qdf[data_end - 1] == b'\n' {
            data_end -= 1;
        }
        if data_end > data_start && qdf[data_end - 1] == b'\r' {
            data_end -= 1;
        }
        let dict_search_start = qdf[..kw_pos]
            .windows(4)
            .rposition(|w| w == b" obj")
            .unwrap_or(0);
        let header = String::from_utf8_lossy(&qdf[dict_search_start..kw_pos]).into_owned();
        out.push((header, qdf[data_start..data_end].to_vec()));
        pos = data_start + end_rel + 9;
    }
    out
}

// ---------------------------------------------------------------------------
// 1. Compaction size reduction test (30 incremental edits on a 10-page doc)
// ---------------------------------------------------------------------------

#[test]
fn compaction_reduces_30_revision_10_page_pdf_by_over_50_percent() {
    let builder = LargeTtfBuilder::with_glyphs("HLXCompactSerif", 256);
    let font_bytes = builder.build();
    let font_hash = ContentHash::hash_bytes(&font_bytes);

    let mut resources = ResourceRegistry::new();
    let fid = resources
        .register_font(FontDescriptor {
            family_name: "HLXCompactSerif".to_string(),
            postscript_name: "HLXCompactSerif".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();

    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [0x42; 16]);
    session.provide_font_bytes(font_hash, font_bytes);

    let make_page = |page_idx: u32, rev: u32| -> PageScene {
        let mut items = Vec::new();
        for line in 0..18u64 {
            let text = format!(
                "Page {} Revision {} Line {}: The quick brown fox jumps over the lazy dog 0123456789.",
                page_idx + 1,
                rev,
                line + 1
            );
            let glyphs = make_text_glyphs(&builder, &text, 10.5);
            items.push(make_glyph_run_item(
                u64::from(page_idx) * 1000 + line * 10 + 1,
                fid,
                48.0,
                72.0 + line as f64 * 18.0,
                10.5,
                Color::Rgba8 {
                    r: 20,
                    g: 24,
                    b: 32,
                    a: 255,
                },
                Some(StructTag::Paragraph),
                glyphs,
            ));
        }
        items.push(make_rect_path_item(
            u64::from(page_idx) * 1000 + 900,
            48.0,
            420.0,
            516.0,
            24.0,
            Some(Color::Rgba8 {
                r: 230,
                g: 236,
                b: 245,
                a: 255,
            }),
            Some(Color::Rgba8 {
                r: 40,
                g: 80,
                b: 140,
                a: 255,
            }),
            None,
        ));
        PageScene::new(page_idx, Size::US_LETTER, items, &resources).unwrap()
    };

    let mut pages: Vec<PageScene> = (0..10).map(|i| make_page(i, 0)).collect();
    let mut doc = DocumentScene::new(pages.clone(), resources.clone()).unwrap();
    session.initialize(&doc, &resources).unwrap();

    // Apply 30 incremental revisions cycling across all 10 pages.
    for rev in 1..=30u32 {
        let target = (rev - 1) % 10;
        pages[target as usize] = make_page(target, rev);
        let next_doc = DocumentScene::new(pages.clone(), resources.clone()).unwrap();
        let diff = diff_documents(&doc, &next_doc);
        let patch = session.apply_diff(&diff, &next_doc, &resources).unwrap();
        assert!(patch.is_some(), "expected revision {rev} to emit a patch");
        doc = next_doc;
    }

    assert_eq!(session.revision_count(), 30);
    let uncompacted_len = session.full_bytes().len();
    assert_eq!(count_eof_markers(session.full_bytes()), 31);

    let config = ExportConfig {
        profile: ExportProfile::StandardPdf20,
        metadata: DocumentMetadata::default(),
        doc_seed: [0x42; 16],
    };
    let compacted = session.compact_export(&doc, &resources, &config).unwrap();

    assert!(
        compacted.len() * 2 < uncompacted_len,
        "expected compacted ({} bytes) < 50% of 30-rev uncompacted ({} bytes)",
        compacted.len(),
        uncompacted_len
    );
    assert_eq!(count_eof_markers(&compacted), 1);

    let report = verify_xref_chain(&compacted).unwrap();
    assert_eq!(report.revision_count, 1);
    assert_eq!(report.eof_marker_count, 1);

    assert_qpdf_check(&compacted, "compacted_10p_30rev");

    let parsed = HayroPdf::new(compacted).expect("hayro-syntax must parse compacted PDF");
    assert_eq!(parsed.pages().len(), 10);
}

// ---------------------------------------------------------------------------
// 2. Live session compact_in_place + subsequent incremental edit
// ---------------------------------------------------------------------------

#[test]
fn compact_in_place_resets_session_and_supports_subsequent_incremental_edits() {
    let builder = LargeTtfBuilder::with_glyphs("HLXInPlaceFont", 200);
    let font_bytes = builder.build();
    let font_hash = ContentHash::hash_bytes(&font_bytes);

    let mut resources = ResourceRegistry::new();
    let fid = resources
        .register_font(FontDescriptor {
            family_name: "HLXInPlaceFont".to_string(),
            postscript_name: "HLXInPlaceFont".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();

    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [0x77; 16]);
    session.provide_font_bytes(font_hash, font_bytes);

    let make_doc = |rev: u32| {
        let mut pages = Vec::new();
        for p in 0..4u32 {
            let text = format!("InPlace page {} revision {}", p + 1, rev);
            let item = make_glyph_run_item(
                u64::from(p) + 1,
                fid,
                72.0,
                100.0,
                12.0,
                Color::BLACK,
                None,
                make_text_glyphs(&builder, &text, 12.0),
            );
            pages.push(PageScene::new(p, Size::US_LETTER, vec![item], &resources).unwrap());
        }
        DocumentScene::new(pages, resources.clone()).unwrap()
    };

    let mut doc = make_doc(0);
    session.initialize(&doc, &resources).unwrap();

    for rev in 1..=15u32 {
        let next_doc = make_doc(rev);
        let diff = diff_documents(&doc, &next_doc);
        session.apply_diff(&diff, &next_doc, &resources).unwrap();
        doc = next_doc;
    }
    assert_eq!(session.revision_count(), 15);
    assert!(session.dead_byte_estimate() > 0);
    let bloated_len = session.full_bytes().len();

    let reset_bytes = session.compact_in_place(&doc, &resources).unwrap();
    assert_eq!(session.revision_count(), 0);
    assert_eq!(session.dead_byte_estimate(), 0);
    assert_eq!(reset_bytes, session.full_bytes());
    assert_eq!(count_eof_markers(&reset_bytes), 1);
    assert!(reset_bytes.len() < bloated_len);
    assert_qpdf_check(&reset_bytes, "compact_in_place_reset");

    // Apply a brand-new incremental edit after compact_in_place.
    let next_doc = make_doc(16);
    let diff = diff_documents(&doc, &next_doc);
    let patch = session
        .apply_diff(&diff, &next_doc, &resources)
        .unwrap()
        .expect("post-compaction edit must emit a patch");
    assert_eq!(patch.revision, 1);
    assert_eq!(session.revision_count(), 1);
    assert_eq!(count_eof_markers(session.full_bytes()), 2);

    let report = verify_xref_chain(session.full_bytes()).unwrap();
    assert_eq!(report.revision_count, 2);
    assert_qpdf_check(session.full_bytes(), "compact_in_place_after_edit");

    // Uninitialized compact_in_place returns SessionNotInitialized.
    let mut uninit = IncrementalPdfSession::new(PdfVersion::Pdf20, [0u8; 16]);
    assert_eq!(
        uninit.compact_in_place(&next_doc, &resources),
        Err(PdfError::SessionNotInitialized)
    );
}

// ---------------------------------------------------------------------------
// 3. Font subsetting (1,200+ glyphs -> ~40 glyphs), deduplication & Unicode
// ---------------------------------------------------------------------------

#[test]
fn font_subsetting_and_lossless_unicode_text_extraction_with_ligatures() {
    let builder = LargeTtfBuilder::with_glyphs("HLXLargeMathFont", 1250);
    let raw_font = builder.build();
    assert!(
        raw_font.len() > 50_000,
        "expected synthetic 1,250-glyph font > 50 KB, got {}",
        raw_font.len()
    );
    let font_hash = ContentHash::hash_bytes(&raw_font);

    let mut resources = ResourceRegistry::new();
    let fid_primary = resources
        .register_font(FontDescriptor {
            family_name: "HLXLargeMath".to_string(),
            postscript_name: "HLXLargeMathFont".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();

    // Register a SECOND FontId alias with the exact same ContentHash (different metadata) to verify
    // single-subset deduplication (veraPDF Rule 6.2.11.3-2).
    let fid_alias = resources
        .register_font(FontDescriptor {
            family_name: "HLXLargeMathAlias".to_string(),
            postscript_name: "HLXLargeMathFont".to_string(),
            style: FontStyle::Italic,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();
    assert_ne!(fid_primary, fid_alias);

    let font_size = 12.0f32;
    let mut glyphs = Vec::new();
    // Standard ASCII (~15 unique chars) + ligatures (fi, fl, ffi) + Greek/math + SMP italic a.
    let clusters: Vec<(u16, &str)> = vec![
        (builder.glyph_for_char('O'), "O"),
        (builder.glyph_for_char('f'), "f"),
        (100, "fi"),
        (builder.glyph_for_char('c'), "c"),
        (builder.glyph_for_char('e'), "e"),
        (builder.glyph_for_char(' '), " "),
        (101, "fl"),
        (builder.glyph_for_char('o'), "o"),
        (builder.glyph_for_char('w'), "w"),
        (builder.glyph_for_char(' '), " "),
        (builder.glyph_for_char('a'), "a"),
        (102, "ffi"),
        (builder.glyph_for_char('x'), "x"),
        (builder.glyph_for_char(' '), " "),
        (103, "λ"),
        (104, "∑"),
        (105, "∫"),
        (106, "𝑎"),
    ];
    let expected_text: String = clusters.iter().map(|(_, s)| *s).collect();
    for (gid, cluster) in clusters {
        glyphs.push(PositionedGlyph {
            glyph_id: u32::from(gid),
            x_advance: (f32::from(builder.glyph_widths[gid as usize]) / 1000.0) * font_size,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: cluster.to_string(),
        });
    }

    let item_primary = make_glyph_run_item(
        1,
        fid_primary,
        72.0,
        120.0,
        font_size,
        Color::BLACK,
        Some(StructTag::Paragraph),
        glyphs,
    );
    let item_alias = make_glyph_run_item(
        2,
        fid_alias,
        72.0,
        150.0,
        font_size,
        Color::BLACK,
        Some(StructTag::Paragraph),
        make_text_glyphs(&builder, "End test.", font_size),
    );
    let page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![item_primary, item_alias],
        &resources,
    )
    .unwrap();
    let doc = DocumentScene::new(vec![page], resources.clone()).unwrap();

    let mut font_map = BTreeMap::new();
    font_map.insert(font_hash, raw_font.clone());
    let image_map = BTreeMap::new();

    let pdf = compact_export(
        &doc,
        &resources,
        &font_map,
        &image_map,
        &ExportConfig::default(),
    )
    .unwrap();
    assert_qpdf_check(&pdf, "subset_large_synthetic");

    let qdf = expand_qdf(&pdf, "subset_large_synthetic");
    let streams = extract_qdf_streams(&qdf);

    // Exactly ONE subsetted font stream (not 2, despite two distinct FontIds sharing ContentHash).
    let font_streams: Vec<_> = streams
        .iter()
        .filter(|(hdr, _)| hdr.contains("/Length1 "))
        .collect();
    assert_eq!(
        font_streams.len(),
        1,
        "expected exactly 1 subsetted font stream for shared ContentHash"
    );

    let (_, subset_raw_bytes) = font_streams[0];
    let decompressed_font = if font_streams[0].0.contains("/FlateDecode") {
        decompress_to_vec_zlib(subset_raw_bytes).unwrap()
    } else {
        subset_raw_bytes.clone()
    };
    assert!(
        decompressed_font.len() * 10 < raw_font.len(),
        "expected subsetted font ({} bytes) < 10% of raw font ({} bytes)",
        decompressed_font.len(),
        raw_font.len()
    );
    let parsed_face = Face::parse(&decompressed_font, 0).expect("subsetted font must parse");
    assert!(
        parsed_face.number_of_glyphs() <= 45,
        "expected <= 45 glyphs in subsetted font, got {}",
        parsed_face.number_of_glyphs()
    );

    // Verify /ToUnicode CMap recovers multi-character ligatures and SMP math symbol.
    let cmap_texts: Vec<String> = streams
        .iter()
        .filter_map(|(hdr, data)| {
            let raw = if hdr.contains("/FlateDecode") {
                decompress_to_vec_zlib(data).ok()?
            } else {
                data.clone()
            };
            let s = String::from_utf8(raw).ok()?;
            s.contains("begincmap").then_some(s)
        })
        .collect();
    assert_eq!(
        cmap_texts.len(),
        1,
        "expected exactly 1 /ToUnicode CMap stream"
    );
    let gid_map = parse_tounicode_cmap(&cmap_texts[0]);

    // Reconstruct text directly from hayro-syntax TJ/Tj operators + /ToUnicode CMap.
    let parsed_pdf = HayroPdf::new(pdf.clone()).expect("hayro-syntax must parse subset PDF");
    let mut reconstructed = String::new();
    let mut iter = parsed_pdf.pages()[0].typed_operations();
    while let Some(op) = iter.next() {
        let mut decode_bytes = |bytes: &[u8]| {
            for &pair in bytes.as_chunks::<2>().0 {
                let gid = u16::from_be_bytes([pair[0], pair[1]]);
                if let Some(s) = gid_map.get(&gid) {
                    reconstructed.push_str(s);
                }
            }
        };
        match op {
            TypedInstruction::ShowTexts(tj) => {
                for item in tj.0.iter::<hayro_syntax::object::Object<'_>>() {
                    if let hayro_syntax::object::Object::String(s) = item {
                        decode_bytes(s.as_bytes());
                    }
                }
            }
            TypedInstruction::ShowText(tj) => {
                decode_bytes(tj.0.as_bytes());
            }
            _ => {}
        }
    }
    assert!(
        reconstructed.contains(&expected_text),
        "expected reconstructed text {reconstructed:?} to contain {expected_text:?}"
    );
    assert!(reconstructed.contains("End test."));

    // Cross-check with poppler `pdftotext` when installed.
    if let Some(pdftotext_out) = run_pdftotext(&pdf, "subset_large_synthetic") {
        assert!(
            pdftotext_out.contains("fi")
                && pdftotext_out.contains("fl")
                && pdftotext_out.contains("ffi")
                && pdftotext_out.contains('λ')
                && pdftotext_out.contains('∑')
                && pdftotext_out.contains('∫')
                && pdftotext_out.contains('𝑎'),
            "pdftotext failed to recover ligatures/math: {pdftotext_out:?}"
        );
    }

    // Also validate subsetting on a real system OpenType font (DejaVuSans, 6,000+ glyphs) if present.
    let dejavu_path = Path::new("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf");
    if dejavu_path.exists() {
        let real_bytes = std::fs::read(dejavu_path).unwrap();
        let real_face = Face::parse(&real_bytes, 0).unwrap();
        assert!(real_face.number_of_glyphs() > 1000);
        let real_hash = ContentHash::hash_bytes(&real_bytes);
        let mut real_res = ResourceRegistry::new();
        let real_fid = real_res
            .register_font(FontDescriptor {
                family_name: "DejaVu Sans".to_string(),
                postscript_name: "DejaVuSans".to_string(),
                style: FontStyle::Normal,
                weight: 400,
                content_hash: real_hash,
                units_per_em: real_face.units_per_em(),
            })
            .unwrap();
        let phrase = "HotLaTeX fi fl λ∑∫";
        let mut real_glyphs = Vec::new();
        for ch in phrase.chars() {
            let gid = real_face.glyph_index(ch).unwrap().0;
            let adv = (f32::from(
                real_face
                    .glyph_hor_advance(ttf_parser::GlyphId(gid))
                    .unwrap_or(500),
            ) / f32::from(real_face.units_per_em()))
                * 12.0;
            real_glyphs.push(PositionedGlyph {
                glyph_id: u32::from(gid),
                x_advance: adv,
                x_offset: 0.0,
                y_offset: 0.0,
                unicode_cluster: ch.to_string(),
            });
        }
        let real_item = make_glyph_run_item(
            1,
            real_fid,
            72.0,
            100.0,
            12.0,
            Color::BLACK,
            Some(StructTag::Paragraph),
            real_glyphs,
        );
        let real_page = PageScene::new(0, Size::US_LETTER, vec![real_item], &real_res).unwrap();
        let real_doc = DocumentScene::new(vec![real_page], real_res.clone()).unwrap();
        let mut real_fonts = BTreeMap::new();
        real_fonts.insert(real_hash, real_bytes.clone());
        let real_pdf = compact_export(
            &real_doc,
            &real_res,
            &real_fonts,
            &BTreeMap::new(),
            &ExportConfig::default(),
        )
        .unwrap();
        assert_qpdf_check(&real_pdf, "subset_real_dejavu");
        assert!(
            real_pdf.len() * 20 < real_bytes.len(),
            "expected exported PDF ({} bytes) < 5% of full DejaVuSans ({} bytes)",
            real_pdf.len(),
            real_bytes.len()
        );
        if let Some(real_text) = run_pdftotext(&real_pdf, "subset_real_dejavu") {
            assert!(
                real_text.contains(phrase),
                "expected pdftotext to recover {phrase:?}, got {real_text:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Deduplication of identical images and ExtGStates across pages
// ---------------------------------------------------------------------------

#[test]
fn resource_deduplication_images_and_ext_gstates() {
    let png = make_rgb_png(8, 8, 9);
    let img_hash = ContentHash::hash_bytes(&png);

    let mut resources = ResourceRegistry::new();
    // Register two ImageIds pointing to identical bytes (different intrinsic_size forces distinct IDs).
    let img_a = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(8.0, 8.0).unwrap(),
            content_hash: img_hash,
        })
        .unwrap();
    let img_b = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(16.0, 16.0).unwrap(),
            content_hash: img_hash,
        })
        .unwrap();
    assert_ne!(img_a, img_b);

    let mk_img_item = |id: u64, iid: ImageId| {
        SceneItem::new(
            ItemId::from_raw(id),
            Rect::new(40.0, 40.0, 64.0, 64.0).unwrap(),
            SpanId::from_raw(id),
            None,
            SceneKind::Image(ImageItem {
                image_id: iid,
                dest_rect: Rect::new(40.0, 40.0, 64.0, 64.0).unwrap(),
                transform: Transform2D::IDENTITY,
            }),
        )
        .unwrap()
    };
    let mk_alpha_rect = |id: u64| {
        make_rect_path_item(
            id,
            120.0,
            40.0,
            50.0,
            50.0,
            Some(Color::Rgba8 {
                r: 200,
                g: 50,
                b: 50,
                a: 128,
            }),
            None,
            None,
        )
    };

    let p0 = PageScene::new(
        0,
        Size::US_LETTER,
        vec![mk_img_item(1, img_a), mk_alpha_rect(2)],
        &resources,
    )
    .unwrap();
    let p1 = PageScene::new(
        1,
        Size::US_LETTER,
        vec![mk_img_item(3, img_b), mk_alpha_rect(4)],
        &resources,
    )
    .unwrap();
    let doc = DocumentScene::new(vec![p0, p1], resources.clone()).unwrap();

    let mut image_bytes = BTreeMap::new();
    image_bytes.insert(img_hash, png);

    let pdf = compact_export(
        &doc,
        &resources,
        &BTreeMap::new(),
        &image_bytes,
        &ExportConfig::default(),
    )
    .unwrap();
    assert_qpdf_check(&pdf, "dedup_resources");

    let qdf = expand_qdf(&pdf, "dedup_resources");
    let qdf_text = String::from_utf8_lossy(&qdf);
    assert_eq!(count_subslice(&qdf, b"/Subtype /Image"), 1);
    assert_eq!(count_subslice(qdf_text.as_bytes(), b"/ca 0.502"), 1);
}

// ---------------------------------------------------------------------------
// 5. PDF/A-4 (ISO 19005-4) compliance invariants
// ---------------------------------------------------------------------------

#[test]
fn pdf_a4_compliance_invariants_and_qpdf_check() {
    let builder = LargeTtfBuilder::with_glyphs("HLXArchivalFont", 160);
    let raw_font = builder.build();
    let font_hash = ContentHash::hash_bytes(&raw_font);

    let mut resources = ResourceRegistry::new();
    let fid = resources
        .register_font(FontDescriptor {
            family_name: "HLXArchival".to_string(),
            postscript_name: "HLXArchivalFont".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();

    let text_item = make_glyph_run_item(
        1,
        fid,
        72.0,
        100.0,
        12.0,
        Color::Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        },
        Some(StructTag::Paragraph),
        make_text_glyphs(&builder, "Archival PDF/A-4 test.", 12.0),
    );
    let page = PageScene::new(0, Size::A4, vec![text_item], &resources).unwrap();
    let doc = DocumentScene::new(vec![page], resources.clone()).unwrap();

    let mut font_bytes = BTreeMap::new();
    font_bytes.insert(font_hash, raw_font);

    let config = ExportConfig {
        profile: ExportProfile::PdfA4,
        metadata: sample_metadata("Archival Spec <v1> & Notes"),
        doc_seed: [0xA4; 16],
    };

    let pdf = compact_export(&doc, &resources, &font_bytes, &BTreeMap::new(), &config).unwrap();

    // Header: %PDF-2.0 followed by 4 high-bit binary bytes.
    assert!(pdf.starts_with(b"%PDF-2.0\n%"));
    assert!(pdf[10..14].iter().all(|&b| b >= 0x80));
    assert_eq!(count_eof_markers(&pdf), 1);
    assert!(
        !pdf.windows(8).any(|w| w == b"/Encrypt"),
        "PDF/A-4 must never contain /Encrypt"
    );

    assert_qpdf_check(&pdf, "pdf_a4");

    // Verify uncompressed clear-text XMP metadata stream directly in raw PDF bytes.
    let pdf_lossy = String::from_utf8_lossy(&pdf);
    assert!(
        pdf_lossy.contains("/Subtype/XML") || pdf_lossy.contains("/Subtype /XML"),
        "missing /Subtype /XML on XMP metadata stream"
    );
    assert!(pdf_lossy.contains("<pdfaid:part>4</pdfaid:part>"));
    assert!(pdf_lossy.contains("<pdfaid:rev>2020</pdfaid:rev>"));
    assert!(pdf_lossy.contains("Archival Spec &lt;v1&gt; &amp; Notes"));
    assert!(
        pdf_lossy
            .contains("<dc:creator><rdf:Seq><rdf:li>Ada Lovelace</rdf:li></rdf:Seq></dc:creator>")
    );
    assert!(pdf_lossy.contains("<xmp:CreatorTool>hotlatex</xmp:CreatorTool>"));
    assert!(pdf_lossy.contains("<xmp:CreateDate>2026-12-25T12:00:00Z</xmp:CreateDate>"));
    assert!(pdf_lossy.contains("<xmp:ModifyDate>2026-12-25T14:30:00-08:00</xmp:ModifyDate>"));

    // Confirm the XMP metadata stream has NO /Filter entry.
    let qdf = expand_qdf(&pdf, "pdf_a4");
    let streams = extract_qdf_streams(&qdf);
    let xmp_stream = streams
        .iter()
        .find(|(hdr, _)| hdr.contains("/Subtype /XML"))
        .expect("missing XMP metadata stream");
    assert!(
        !xmp_stream.0.contains("/Filter"),
        "XMP metadata stream must be uncompressed (no /Filter): {}",
        xmp_stream.0
    );

    // Confirm /OutputIntents contains sRGB ICC profile with valid 'acsp' signature.
    let qdf_text = String::from_utf8_lossy(&qdf);
    assert!(qdf_text.contains("/OutputIntents"));
    assert!(qdf_text.contains("/S /GTS_PDFA1"));
    assert!(qdf_text.contains("/OutputConditionIdentifier (sRGB)"));

    let icc_stream = streams
        .iter()
        .find(|(hdr, _)| hdr.contains("/N 3"))
        .expect("missing embedded sRGB ICC profile stream");
    let icc_bytes = if icc_stream.0.contains("/FlateDecode") {
        decompress_to_vec_zlib(&icc_stream.1).unwrap()
    } else {
        icc_stream.1.clone()
    };
    assert!(icc_bytes.len() >= 128);
    assert_eq!(&icc_bytes[36..40], b"acsp");
    assert_eq!(&icc_bytes[16..20], b"RGB ");

    // Missing font bytes -> PdfError::UnembeddedFont.
    let err = compact_export(
        &doc,
        &resources,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &config,
    )
    .unwrap_err();
    assert!(
        matches!(err, PdfError::UnembeddedFont { font_id, .. } if font_id == fid),
        "expected UnembeddedFont, got {err:?}"
    );

    // DeviceCMYK under PDF/A-4 -> PdfError::ComplianceViolation.
    let cmyk_item = make_rect_path_item(
        99,
        10.0,
        10.0,
        50.0,
        20.0,
        Some(Color::Cmyk {
            c: 0.1,
            m: 0.2,
            y: 0.3,
            k: 0.4,
        }),
        None,
        None,
    );
    let cmyk_page = PageScene::new(0, Size::A4, vec![cmyk_item], &resources).unwrap();
    let cmyk_doc = DocumentScene::new(vec![cmyk_page], resources.clone()).unwrap();
    let cmyk_err = compact_export(
        &cmyk_doc,
        &resources,
        &font_bytes,
        &BTreeMap::new(),
        &config,
    )
    .unwrap_err();
    assert!(matches!(
        cmyk_err,
        PdfError::ComplianceViolation(ref issues)
            if issues.iter().any(|i| matches!(i.kind, ComplianceIssueKind::UnsupportedColorSpace { .. }))
    ));
}

// ---------------------------------------------------------------------------
// 6. PDF/UA-2 & Dual Conformance (PdfA4AndUA2) Tagged PDF invariants
// ---------------------------------------------------------------------------

#[test]
fn pdf_ua2_and_dual_conformance_tagged_pdf_and_qpdf_check() {
    let builder = LargeTtfBuilder::with_glyphs("HLXTaggedFont", 160);
    let raw_font = builder.build();
    let font_hash = ContentHash::hash_bytes(&raw_font);
    let png = make_rgb_png(4, 4, 3);
    let img_hash = ContentHash::hash_bytes(&png);

    let mut resources = ResourceRegistry::new();
    let fid = resources
        .register_font(FontDescriptor {
            family_name: "HLXTagged".to_string(),
            postscript_name: "HLXTaggedFont".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();
    let iid = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(4.0, 4.0).unwrap(),
            content_hash: img_hash,
        })
        .unwrap();

    let h1 = make_glyph_run_item(
        1,
        fid,
        72.0,
        72.0,
        18.0,
        Color::BLACK,
        Some(StructTag::Heading(1)),
        make_text_glyphs(&builder, "Chapter One", 18.0),
    );
    let h2 = make_glyph_run_item(
        2,
        fid,
        72.0,
        104.0,
        14.0,
        Color::BLACK,
        Some(StructTag::Heading(2)),
        make_text_glyphs(&builder, "Section", 14.0),
    );
    let para = make_glyph_run_item(
        3,
        fid,
        72.0,
        130.0,
        11.0,
        Color::BLACK,
        Some(StructTag::Paragraph),
        make_text_glyphs(&builder, "Body text.", 11.0),
    );
    let formula = make_glyph_run_item(
        4,
        fid,
        72.0,
        160.0,
        11.0,
        Color::BLACK,
        Some(StructTag::Formula {
            alt_latex: "E = mc^2".to_string(),
        }),
        make_text_glyphs(&builder, "E=mc2", 11.0),
    );
    let fig_img = SceneItem::new(
        ItemId::from_raw(5),
        Rect::new(72.0, 180.0, 64.0, 48.0).unwrap(),
        SpanId::from_raw(5),
        None,
        SceneKind::Image(ImageItem {
            image_id: iid,
            dest_rect: Rect::new(72.0, 180.0, 64.0, 48.0).unwrap(),
            transform: Transform2D::IDENTITY,
        }),
    )
    .unwrap();
    let figure = SceneItem::group(
        ItemId::from_raw(6),
        SpanId::from_raw(6),
        Some(StructTag::Figure {
            alt_text: "Sample diagram showing incremental flow".to_string(),
        }),
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![fig_img],
        },
    )
    .unwrap();
    let table = make_rect_path_item(
        7,
        72.0,
        240.0,
        200.0,
        40.0,
        Some(Color::Rgba8 {
            r: 240,
            g: 240,
            b: 240,
            a: 255,
        }),
        Some(Color::BLACK),
        Some(StructTag::Table),
    );
    let list_item = make_glyph_run_item(
        8,
        fid,
        90.0,
        305.0,
        11.0,
        Color::BLACK,
        Some(StructTag::ListItem),
        make_text_glyphs(&builder, "Item A", 11.0),
    );
    let list = SceneItem::group(
        ItemId::from_raw(9),
        SpanId::from_raw(9),
        Some(StructTag::List),
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![list_item],
        },
    )
    .unwrap();
    let artifact = make_glyph_run_item(
        10,
        fid,
        72.0,
        760.0,
        9.0,
        Color::BLACK,
        Some(StructTag::Artifact),
        make_text_glyphs(&builder, "Running footer", 9.0),
    );
    // Untagged decorative rule -> MUST be wrapped in /Artifact BMC ... EMC.
    let untagged_rule =
        make_rect_path_item(11, 72.0, 320.0, 468.0, 1.0, Some(Color::BLACK), None, None);
    let link = SceneItem::new(
        ItemId::from_raw(12),
        Rect::new(72.0, 118.0, 60.0, 14.0).unwrap(),
        SpanId::from_raw(12),
        None,
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 118.0, 60.0, 14.0).unwrap(),
            target: LinkTarget::ExternalUri("https://example.org".to_string()),
            border: None,
        }),
    )
    .unwrap();

    let page0 = PageScene::new(
        0,
        Size::US_LETTER,
        vec![
            h1,
            h2,
            para,
            formula,
            figure,
            table,
            list,
            artifact,
            untagged_rule,
            link,
        ],
        &resources,
    )
    .unwrap();
    let doc = DocumentScene::new(vec![page0], resources.clone()).unwrap();

    let mut font_bytes = BTreeMap::new();
    font_bytes.insert(font_hash, raw_font);
    let mut image_bytes = BTreeMap::new();
    image_bytes.insert(img_hash, png);

    for profile in [ExportProfile::PdfUA2, ExportProfile::PdfA4AndUA2] {
        let label = match profile {
            ExportProfile::PdfUA2 => "pdf_ua2",
            ExportProfile::PdfA4AndUA2 => "pdf_a4_and_ua2",
            _ => unreachable!(),
        };
        let config = ExportConfig {
            profile,
            metadata: sample_metadata("Accessible Document"),
            doc_seed: [0x24; 16],
        };
        let pdf = compact_export(&doc, &resources, &font_bytes, &image_bytes, &config).unwrap();
        assert_qpdf_check(&pdf, label);
        assert_eq!(count_eof_markers(&pdf), 1);

        let pdf_lossy = String::from_utf8_lossy(&pdf);
        assert!(pdf_lossy.contains("<pdfuaid:part>2</pdfuaid:part>"));
        assert!(pdf_lossy.contains("<pdfuaid:rev>2024</pdfuaid:rev>"));
        if profile == ExportProfile::PdfA4AndUA2 {
            assert!(pdf_lossy.contains("<pdfaid:part>4</pdfaid:part>"));
            assert!(pdf_lossy.contains("<pdfaid:rev>2020</pdfaid:rev>"));
        }

        let qdf = expand_qdf(&pdf, label);
        let qdf_text = String::from_utf8_lossy(&qdf);
        assert!(
            qdf_text.contains("/MarkInfo << /Marked true >>") || qdf_text.contains("/Marked true")
        );
        assert!(qdf_text.contains("/Lang (en-US)"));
        assert!(qdf_text.contains("/DisplayDocTitle true"));
        assert!(qdf_text.contains("/StructTreeRoot"));
        assert!(qdf_text.contains("/ParentTree"));
        assert!(qdf_text.contains("/StructParents 0"));
        assert!(qdf_text.contains("http://iso.org/pdf2/ssn"));

        for tag in [
            "/S /Document",
            "/S /H1",
            "/S /H2",
            "/S /P",
            "/S /Formula",
            "/S /Figure",
            "/S /Table",
            "/S /L",
            "/S /LI",
            "/S /Link",
        ] {
            assert!(
                qdf_text.contains(tag),
                "{label}: missing structure role {tag}"
            );
        }
        assert!(qdf_text.contains("/Alt (E = mc^2)"));
        assert!(qdf_text.contains("/Alt (Sample diagram showing incremental flow)"));

        // Verify content stream wraps every tagged item in BDC/EMC and artifacts in /Artifact BMC.
        let streams = extract_qdf_streams(&qdf);
        let content_streams: Vec<String> = streams
            .iter()
            .filter_map(|(hdr, data)| {
                let decoded = if hdr.contains("/FlateDecode") {
                    decompress_to_vec_zlib(data).ok()?
                } else {
                    data.clone()
                };
                let s = String::from_utf8(decoded).ok()?;
                if s.contains("BDC") || s.contains("BMC") {
                    Some(s)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(content_streams.len(), 1);
        let cs = &content_streams[0];
        for marker in [
            "/H1<</MCID",
            "/H2<</MCID",
            "/P<</MCID",
            "/Formula<</MCID",
            "/Figure<</MCID",
            "/Table<</MCID",
            "/LI<</MCID",
            "/Artifact BMC",
        ] {
            assert!(
                cs.contains(marker),
                "{label}: content stream missing {marker}:\n{cs}"
            );
        }
        assert_eq!(
            cs.matches("/Artifact BMC").count(),
            2,
            "expected both explicit Artifact and untagged decorative rule to be wrapped in /Artifact BMC"
        );
    }
}

// ---------------------------------------------------------------------------
// 7. Strict PDF/UA-2 compliance validation errors
// ---------------------------------------------------------------------------

#[test]
fn pdf_ua2_strict_compliance_validation_errors() {
    let resources = ResourceRegistry::new();
    let fig_no_alt = SceneItem::new(
        ItemId::from_raw(42),
        Rect::new(10.0, 10.0, 50.0, 50.0).unwrap(),
        SpanId::from_raw(42),
        Some(StructTag::Figure {
            alt_text: "   ".to_string(),
        }),
        SceneKind::Path(PathItem {
            commands: vec![PathCmd::MoveTo(Point { x: 10.0, y: 10.0 })],
            fill: None,
            stroke: None,
        }),
    )
    .unwrap();
    let formula_no_alt = SceneItem::new(
        ItemId::from_raw(43),
        Rect::new(10.0, 70.0, 50.0, 20.0).unwrap(),
        SpanId::from_raw(43),
        Some(StructTag::Formula {
            alt_latex: String::new(),
        }),
        SceneKind::Path(PathItem {
            commands: vec![PathCmd::MoveTo(Point { x: 10.0, y: 70.0 })],
            fill: None,
            stroke: None,
        }),
    )
    .unwrap();
    let page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![fig_no_alt, formula_no_alt],
        &resources,
    )
    .unwrap();
    let doc = DocumentScene::new(vec![page], resources.clone()).unwrap();

    let config = ExportConfig {
        profile: ExportProfile::PdfUA2,
        metadata: DocumentMetadata {
            title: None,
            language: " ".to_string(),
            ..DocumentMetadata::default()
        },
        doc_seed: [0u8; 16],
    };

    let err = compact_export(
        &doc,
        &resources,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &config,
    )
    .unwrap_err();
    let PdfError::ComplianceViolation(issues) = err else {
        panic!("expected PdfError::ComplianceViolation, got {err:?}");
    };
    assert!(
        issues
            .iter()
            .any(|i| matches!(i.kind, ComplianceIssueKind::MissingTitle))
    );
    assert!(
        issues
            .iter()
            .any(|i| matches!(i.kind, ComplianceIssueKind::MissingLanguage))
    );
    assert!(issues.iter().any(|i| matches!(
        i.kind,
        ComplianceIssueKind::MissingFigureAltText {
            page_index: 0,
            item_id
        } if item_id == ItemId::from_raw(42)
    )));
    assert!(issues.iter().any(|i| matches!(
        i.kind,
        ComplianceIssueKind::MissingFormulaAltText {
            page_index: 0,
            item_id
        } if item_id == ItemId::from_raw(43)
    )));
}

// ---------------------------------------------------------------------------
// 8. Byte-for-byte determinism across all ExportProfiles
// ---------------------------------------------------------------------------

#[test]
fn determinism_byte_for_byte_identical_across_all_profiles() {
    let builder = LargeTtfBuilder::with_glyphs("HLXDetFont", 140);
    let raw_font = builder.build();
    let font_hash = ContentHash::hash_bytes(&raw_font);

    let mut resources = ResourceRegistry::new();
    let fid = resources
        .register_font(FontDescriptor {
            family_name: "HLXDet".to_string(),
            postscript_name: "HLXDetFont".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 1000,
        })
        .unwrap();

    let item = make_glyph_run_item(
        1,
        fid,
        72.0,
        100.0,
        12.0,
        Color::BLACK,
        Some(StructTag::Paragraph),
        make_text_glyphs(&builder, "Deterministic output.", 12.0),
    );
    let page = PageScene::new(0, Size::US_LETTER, vec![item], &resources).unwrap();
    let doc = DocumentScene::new(vec![page], resources.clone()).unwrap();

    let mut font_bytes = BTreeMap::new();
    font_bytes.insert(font_hash, raw_font);

    for profile in [
        ExportProfile::StandardPdf20,
        ExportProfile::PdfA4,
        ExportProfile::PdfUA2,
        ExportProfile::PdfA4AndUA2,
    ] {
        let config = ExportConfig {
            profile,
            metadata: sample_metadata("Deterministic Test"),
            doc_seed: [0xDE; 16],
        };
        let a = compact_export(&doc, &resources, &font_bytes, &BTreeMap::new(), &config).unwrap();
        let b = compact_export(&doc, &resources, &font_bytes, &BTreeMap::new(), &config).unwrap();
        assert_eq!(a, b, "profile {profile:?} output was not deterministic");
    }
}

#[test]
fn link_frames_are_written_for_the_screen_only() {
    let resources = ResourceRegistry::new();
    let rect = Rect::new(72.0, 90.0, 80.0, 16.0).unwrap();
    let link = |id: u64, border: Option<LinkBorder>| {
        let kind = SceneKind::LinkAnnotation(LinkAnnotation {
            rect,
            target: LinkTarget::ExternalUri(format!("https://example.org/{id}")),
            border,
        });
        SceneItem::new(ItemId::from_raw(id), rect, SpanId::from_raw(1), None, kind).unwrap()
    };
    let frame = LinkBorder {
        width_pt: 1.0,
        color: Color::rgb8(0, 255, 255),
        dash: vec![3.0, 2.0],
        underline: false,
    };
    let underline = LinkBorder {
        dash: Vec::new(),
        underline: true,
        ..frame.clone()
    };
    let page = |items| PageScene::new(0, Size::US_LETTER, items, &resources).unwrap();
    let plain = page(vec![link(1, None)]);
    let framed = page(vec![link(1, Some(frame.clone()))]);
    assert_ne!(plain.pdf_hash, framed.pdf_hash);
    assert_eq!(plain.visual_hash, framed.visual_hash);

    let doc = DocumentScene {
        pages: vec![page(vec![
            link(1, None),
            link(2, Some(frame)),
            link(3, Some(underline)),
        ])],
        resources: resources.clone(),
        ..DocumentScene::default()
    };
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [7; 16]);
    session.initialize(&doc, &resources).unwrap();
    let export = |profile| {
        let config = ExportConfig {
            profile,
            metadata: sample_metadata("links"),
            doc_seed: [7; 16],
        };
        compact_export(
            &doc,
            &resources,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &config,
        )
        .unwrap()
    };
    let live = session.full_bytes().to_vec();
    for (label, pdf) in [
        ("live", live),
        ("compacted", export(ExportProfile::StandardPdf20)),
    ] {
        assert_qpdf_check(&pdf, label);
        let text = String::from_utf8_lossy(&expand_qdf(&pdf, label))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(count_subslice(text.as_bytes(), b"/Border [ 0 0 0 ]"), 1);
        assert!(text.contains("/Border [ 0 0 1 [ 3 2 ] ]"), "{text}");
        assert!(text.contains("/C [ 0 1 1 ]"), "{text}");
        assert!(
            text.contains("/BS << /S /U /Type /Border /W 1 >>"),
            "{text}"
        );
    }
    // PDF/A-4 prints annotations, so it has no frames.
    let archival = expand_qdf(&export(ExportProfile::PdfA4), "a4");
    assert_eq!(count_subslice(&archival, b"/C ["), 0);
}

/// Two overlapping red squares in a layer over a yellow page, the second one in a
/// layer of its own if `inner` is set.
fn layered_page(opacity: f32, compositing: Compositing, inner: Option<Compositing>) -> PageScene {
    let mut second = square(3, Color::rgb8(200, 0, 0));
    if let Some(inner) = inner {
        second = layer(
            5,
            0.5,
            inner,
            vec![second, square(6, Color::rgb8(0, 0, 200))],
        );
    }
    let children = vec![square(2, Color::rgb8(200, 0, 0)), second];
    let background = make_rect_path_item(
        1,
        0.0,
        0.0,
        100.0,
        100.0,
        Some(Color::rgb8(255, 255, 0)),
        None,
        None,
    );
    let items = vec![background, layer(4, opacity, compositing, children)];
    let size = Size::new(100.0, 100.0).unwrap();
    PageScene::new(0, size, items, &ResourceRegistry::new()).unwrap()
}

fn square(id: u64, color: Color) -> SceneItem {
    make_rect_path_item(id, 20.0, 20.0, 40.0, 40.0, Some(color), None, None)
}

fn layer(id: u64, opacity: f32, compositing: Compositing, children: Vec<SceneItem>) -> SceneItem {
    let group = GroupItem {
        transform: Transform2D::IDENTITY,
        clip: None,
        clip_rule: hlx_scene::FillRule::NonZero,
        opacity,
        compositing,
        children,
    };
    SceneItem::group(ItemId::from_raw(id), SpanId::from_raw(id), None, group).unwrap()
}

#[test]
fn a_figure_in_a_group_gets_a_group() {
    let png = make_rgb_png(8, 8, 9);
    let content_hash = ContentHash::hash_bytes(&png);
    let mut resources = ResourceRegistry::new();
    let image = ImageDescriptor {
        format: ImageFormat::Png,
        intrinsic_size: Size::new(8.0, 8.0).unwrap(),
        content_hash,
    };
    let image_id = resources.register_image(image).unwrap();
    for grouped in [false, true] {
        let area = Rect::new(10.0, 10.0, 50.0, 50.0).unwrap();
        let kind = SceneKind::Image(ImageItem {
            image_id,
            dest_rect: area,
            transform: Transform2D::IDENTITY,
        });
        let id = ItemId::from_raw(1);
        let figure = SceneItem::new(id, area, SpanId::DETACHED, None, kind).unwrap();
        let compositing = Compositing {
            grouped,
            ..Compositing::default()
        };
        let items = vec![layer(2, 0.5, compositing, vec![figure])];
        let size = Size::new(100.0, 100.0).unwrap();
        let page = PageScene::new(0, size, items, &resources).unwrap();
        let document = DocumentScene::new(vec![page], resources.clone()).unwrap();
        let images = BTreeMap::from([(content_hash, png.clone())]);
        let config = ExportConfig::default();
        let pdf =
            compact_export(&document, &resources, &BTreeMap::new(), &images, &config).unwrap();
        assert_qpdf_check(&pdf, "figure");
        let text = String::from_utf8_lossy(&expand_qdf(&pdf, "figure")).into_owned();
        assert_eq!(text.contains("/S /Transparency"), grouped);
    }
}

#[test]
fn layers_become_transparency_groups() {
    let document = |page: PageScene| DocumentScene {
        pages: vec![page],
        ..DocumentScene::default()
    };
    let multiply = Compositing {
        blend_mode: BlendMode::Multiply,
        isolated: true,
        knockout: true,
        grouped: true,
    };
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [3; 16]);
    let first = document(layered_page(0.5, Compositing::default(), None));
    session
        .initialize(&first, &ResourceRegistry::new())
        .unwrap();
    let text = String::from_utf8_lossy(&expand_qdf(session.full_bytes(), "layer")).into_owned();
    assert_eq!(text.matches("/S /Transparency").count(), 1, "{text}");
    assert!(text.contains("/I false") && text.contains("/K false"));
    assert!(text.contains("/Gr0 Do") && !text.contains("/BM"));
    assert_qpdf_check(session.full_bytes(), "layer");

    // The edit writes new forms, one inside the other.
    let nested = Compositing {
        blend_mode: BlendMode::Screen,
        ..Compositing::default()
    };
    let second = document(layered_page(1.0, multiply, Some(nested)));
    let empty = ResourceRegistry::new();
    let patch = diff_documents(&first, &second);
    session.apply_diff(&patch, &second, &empty).unwrap();
    let full = session.full_bytes().to_vec();
    assert_qpdf_check(&full, "layer_edit");
    let export = |profile| {
        let config = ExportConfig {
            profile,
            metadata: sample_metadata("Layers"),
            doc_seed: [0x24; 16],
        };
        let none = BTreeMap::new();
        compact_export(&second, &empty, &none, &BTreeMap::new(), &config).unwrap()
    };
    let tagged = export(ExportProfile::PdfA4AndUA2);
    for pdf in [&full, &export(ExportProfile::default()), &tagged] {
        assert_qpdf_check(pdf, "layers");
        let text = String::from_utf8_lossy(&expand_qdf(pdf, "layers")).into_owned();
        for expected in [
            "/BM /Multiply",
            "/BM /Screen",
            "/I true",
            "/K true",
            "/Gr0 Do",
            "/Gr1 Do",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
    }
    // One mark for the background and one for the whole layer.
    let text = String::from_utf8_lossy(&expand_qdf(&tagged, "layers")).into_owned();
    assert_eq!(text.matches("/Artifact BMC").count(), 2, "{text}");
}
