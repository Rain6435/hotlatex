#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use hayro_syntax::Pdf as HayroPdf;
use hayro_syntax::content::ops::TypedInstruction;
use hlx_pdf_inc::{
    IncrementalPdfSession, PdfError, PdfVersion, REFS_PER_LIVE_FONT, verify_xref_chain,
};
use hlx_scene::{
    Color, ContentHash, DocumentScene, FillRule, FillStyle, FontDescriptor, FontId, FontStyle,
    GlyphRun, GroupItem, ImageDescriptor, ImageFormat, ImageId, ImageItem, ItemId, LineCap,
    LineJoin, LinkAnnotation, LinkTarget, PageScene, PathCmd, PathItem, Point, PositionedGlyph,
    Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId, StrokeStyle, Transform2D,
    diff_documents,
};
use miniz_oxide::deflate::compress_to_vec_zlib;

// ---------------------------------------------------------------------------
// Deterministic synthetic font & image builders (no OS asset dependencies)
// ---------------------------------------------------------------------------

struct TtfBuilder {
    units_per_em: u16,
    ascender: i16,
    descender: i16,
    cap_height: i16,
    postscript_name: String,
    glyph_widths: Vec<u16>,
    bmp_mappings: Vec<(u16, u16)>,
    smp_mappings: Vec<(u32, u16)>,
}

impl TtfBuilder {
    fn sample(ps_name: &str, extra_width: u16) -> Self {
        Self {
            units_per_em: 1000,
            ascender: 800,
            descender: -200,
            cap_height: 700,
            postscript_name: ps_name.to_string(),
            // GID 0: .notdef, 1: 'A', 2: 'B', 3: 'C', 4: ' ', 5: 'λ', 6: '𝑎' (U+1D44E), 7..=10: digits/extras
            glyph_widths: vec![
                500,
                600 + extra_width,
                620 + extra_width,
                580 + extra_width,
                250,
                550,
                520,
                500,
                500,
                500,
                500,
            ],
            bmp_mappings: vec![
                (b' ' as u16, 4),
                (b'0' as u16, 7),
                (b'1' as u16, 8),
                (b'2' as u16, 9),
                (b'3' as u16, 10),
                (b'A' as u16, 1),
                (b'B' as u16, 2),
                (b'C' as u16, 3),
                (0x03BB, 5), // 'λ'
            ],
            smp_mappings: vec![(0x1D44E, 6)], // '𝑎'
        }
    }

    fn build(&self) -> Vec<u8> {
        let num_glyphs = self.glyph_widths.len() as u16;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&self.units_per_em.to_be_bytes());
        head[36..38].copy_from_slice(&(-50i16).to_be_bytes());
        head[38..40].copy_from_slice(&self.descender.to_be_bytes());
        head[40..42].copy_from_slice(&900i16.to_be_bytes());
        head[42..44].copy_from_slice(&self.ascender.to_be_bytes());
        head[50..52].copy_from_slice(&0i16.to_be_bytes());
        tables.push((*b"head", head));

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&self.ascender.to_be_bytes());
        hhea[6..8].copy_from_slice(&self.descender.to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"hhea", hhea));

        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"maxp", maxp));

        let mut hmtx = Vec::with_capacity(self.glyph_widths.len() * 4);
        for &w in &self.glyph_widths {
            hmtx.extend_from_slice(&w.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }
        tables.push((*b"hmtx", hmtx));

        tables.push((*b"loca", vec![0u8; (self.glyph_widths.len() + 1) * 2]));
        tables.push((*b"glyf", vec![0u8; 4]));

        let mut os2 = vec![0u8; 96];
        os2[0..2].copy_from_slice(&4u16.to_be_bytes());
        os2[68..70].copy_from_slice(&self.ascender.to_be_bytes());
        os2[70..72].copy_from_slice(&self.descender.to_be_bytes());
        os2[88..90].copy_from_slice(&self.cap_height.to_be_bytes());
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
    // Test CRC (ignored by our decoder, zeroed for simplicity).
    out.extend_from_slice(&0u32.to_be_bytes());
}

fn make_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    png_chunk(&mut out, b"IHDR", &ihdr);

    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(if y == 0 { 0 } else { 2 }); // mix None and Up filters
        for x in 0..width {
            let r = ((x * 60 + y * 20) % 256) as u8;
            let g = ((x * 30 + y * 80) % 256) as u8;
            let b = 200u8;
            let a = if (x + y) % 2 == 0 { 255 } else { 128 };
            raw.extend_from_slice(&[r, g, b, a]);
        }
    }
    let idat = compress_to_vec_zlib(&raw, 6);
    png_chunk(&mut out, b"IDAT", &idat);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn make_valid_jpeg_1x1() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x10, 0x0B, 0x0C, 0x0E, 0x0C,
        0x0A, 0x10, 0x0E, 0x0D, 0x0E, 0x12, 0x11, 0x10, 0x13, 0x18, 0x28, 0x1A, 0x18, 0x16, 0x16,
        0x18, 0x31, 0x23, 0x25, 0x1D, 0x28, 0x3A, 0x33, 0x3D, 0x3C, 0x39, 0x33, 0x38, 0x37, 0x40,
        0x48, 0x5C, 0x4E, 0x40, 0x44, 0x57, 0x45, 0x37, 0x38, 0x50, 0x6D, 0x51, 0x57, 0x5F, 0x62,
        0x67, 0x68, 0x67, 0x3E, 0x4D, 0x71, 0x79, 0x70, 0x64, 0x78, 0x5C, 0x65, 0x67, 0x63, 0xFF,
        0xDB, 0x00, 0x43, 0x01, 0x11, 0x12, 0x12, 0x18, 0x15, 0x18, 0x2F, 0x1A, 0x1A, 0x2F, 0x63,
        0x42, 0x38, 0x42, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
        0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
        0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63,
        0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0x63, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01,
        0x00, 0x01, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xFF, 0xC4, 0x00,
        0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
        0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A,
        0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9,
        0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6,
        0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
        0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00, 0x02, 0x01, 0x02,
        0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02,
        0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
        0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
        0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47,
        0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84,
        0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A,
        0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
        0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4,
        0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA,
        0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01,
        0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0x86, 0x8A, 0x28, 0xAF, 0x58, 0xF3, 0x4F,
        0xFF, 0xD9,
    ]
}

fn make_glyph_run(
    item_id: u64,
    font_id: FontId,
    text: &str,
    y_top: f64,
    color: Color,
) -> SceneItem {
    let mut glyphs = Vec::new();
    for ch in text.chars() {
        let (gid, adv) = match ch {
            'A' => (1u32, 7.2f32),
            'B' => (2u32, 7.44f32),
            'C' => (3u32, 6.96f32),
            ' ' => (4u32, 3.0f32),
            'λ' => (5u32, 6.6f32),
            '𝑎' => (6u32, 6.24f32),
            '0' => (7u32, 6.0f32),
            '1' => (8u32, 6.0f32),
            '2' => (9u32, 6.0f32),
            '3' => (10u32, 6.0f32),
            _ => (1u32, 6.0f32),
        };
        glyphs.push(PositionedGlyph {
            glyph_id: gid,
            x_advance: adv,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: ch.to_string(),
        });
    }
    let width: f64 = glyphs.iter().map(|g| f64::from(g.x_advance)).sum();
    SceneItem::new(
        ItemId::from_raw(item_id),
        Rect::new(72.0, y_top - 10.0, width.max(1.0), 12.0).unwrap(),
        SpanId::from_raw(item_id),
        None,
        SceneKind::GlyphRun(GlyphRun {
            font: font_id,
            font_size_pt: 12.0,
            color,
            origin: Point::new(72.0, y_top).unwrap(),
            glyphs,
        }),
    )
    .unwrap()
}

fn make_text_page(
    page_index: u32,
    font_id: FontId,
    text: &str,
    resources: &ResourceRegistry,
) -> PageScene {
    let items = vec![make_glyph_run(
        u64::from(page_index) * 100 + 1,
        font_id,
        text,
        100.0,
        Color::BLACK,
    )];
    PageScene::new(page_index, Size::US_LETTER, items, resources).unwrap()
}

fn make_rich_page(
    page_index: u32,
    font_id: FontId,
    target_page: u32,
    resources: &ResourceRegistry,
) -> PageScene {
    let text_item = make_glyph_run(
        u64::from(page_index) * 100 + 1,
        font_id,
        "ABC ABC",
        100.0,
        Color::rgba8(20, 40, 120, 200),
    );
    let path_item = SceneItem::new(
        ItemId::from_raw(u64::from(page_index) * 100 + 2),
        Rect::new(72.0, 140.0, 200.0, 60.0).unwrap(),
        SpanId::from_raw(2),
        None,
        SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point::new(72.0, 140.0).unwrap()),
                PathCmd::LineTo(Point::new(272.0, 140.0).unwrap()),
                PathCmd::CubicTo {
                    ctrl1: Point::new(272.0, 180.0).unwrap(),
                    ctrl2: Point::new(200.0, 200.0).unwrap(),
                    to: Point::new(72.0, 180.0).unwrap(),
                },
                PathCmd::Close,
            ],
            fill: Some(FillStyle {
                color: Color::cmyk(0.1, 0.2, 0.3, 0.0).unwrap(),
                rule: FillRule::EvenOdd,
            }),
            stroke: Some(StrokeStyle {
                color: Color::gray(0.25).unwrap(),
                width: 1.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Bevel,
                miter_limit: 4.0,
                dash_array: vec![4.0, 2.0],
                dash_phase: 1.0,
            }),
        }),
    )
    .unwrap();
    let group_child = make_glyph_run(
        u64::from(page_index) * 100 + 3,
        font_id,
        "AB",
        20.0,
        Color::rgb8(10, 10, 10),
    );
    let group_item = SceneItem::group(
        ItemId::from_raw(u64::from(page_index) * 100 + 4),
        SpanId::from_raw(4),
        None,
        GroupItem {
            transform: Transform2D::translate(10.0, 220.0).unwrap(),
            clip: Some(vec![
                PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(200.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(200.0, 40.0).unwrap()),
                PathCmd::LineTo(Point::new(0.0, 40.0).unwrap()),
                PathCmd::Close,
            ]),
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 0.75,
            compositing: Default::default(),
            children: vec![group_child],
        },
    )
    .unwrap();
    let internal_link = SceneItem::new(
        ItemId::from_raw(u64::from(page_index) * 100 + 5),
        Rect::new(72.0, 90.0, 80.0, 16.0).unwrap(),
        SpanId::from_raw(5),
        None,
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 90.0, 80.0, 16.0).unwrap(),
            target: LinkTarget::InternalPage {
                page: target_page,
                y_pt: 72.0,
            },
            border: None,
        }),
    )
    .unwrap();
    let uri_link = SceneItem::new(
        ItemId::from_raw(u64::from(page_index) * 100 + 6),
        Rect::new(160.0, 90.0, 100.0, 16.0).unwrap(),
        SpanId::from_raw(6),
        None,
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(160.0, 90.0, 100.0, 16.0).unwrap(),
            target: LinkTarget::ExternalUri("https://example.org/hotlatex".to_string()),
            border: None,
        }),
    )
    .unwrap();
    PageScene::new(
        page_index,
        Size::US_LETTER,
        vec![text_item, path_item, group_item, internal_link, uri_link],
        resources,
    )
    .unwrap()
}

fn count_eof_markers(bytes: &[u8]) -> usize {
    bytes.windows(5).filter(|w| *w == b"%%EOF").count()
}

fn temp_pdf_path(label: &str) -> std::path::PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "hlx_t06_{}_{}_{}.pdf",
        label,
        std::process::id(),
        id
    ))
}

fn assert_qpdf_check(pdf_bytes: &[u8], label: &str) {
    let path = temp_pdf_path(label);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(pdf_bytes).unwrap();
    }
    let output = Command::new("qpdf")
        .arg("--check")
        .arg(&path)
        .output()
        .expect("qpdf must be installed for T06 verification");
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

fn assert_qpdf_pure_xref_streams(pdf_bytes: &[u8], label: &str) {
    let path = temp_pdf_path(label);
    std::fs::write(&path, pdf_bytes).unwrap();
    let output = Command::new("qpdf")
        .arg("--show-xref")
        .arg(&path)
        .output()
        .expect("qpdf must be installed");
    let _ = std::fs::remove_file(&path);
    assert!(
        output.status.success(),
        "qpdf --show-xref failed for {label}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.is_empty(),
        "qpdf --show-xref returned empty output for {label}"
    );
    // Ensure no classic ASCII `xref` table marker exists anywhere in the file (ignoring `startxref`).
    let has_classic_xref = pdf_bytes.windows(6).any(|w| {
        (w[0] == b'\n' || w[0] == b'\r')
            && &w[1..5] == b"xref"
            && (w[5] == b'\n' || w[5] == b'\r' || w[5] == b' ')
    });
    assert!(
        !has_classic_xref,
        "found forbidden classic ASCII xref table in {label}"
    );
    assert!(
        pdf_bytes.windows(11).any(|w| w == b"/Type /XRef"),
        "missing /Type /XRef stream marker in {label}"
    );
}

fn assert_hayro_parses_pages(pdf_bytes: &[u8], expected_pages: usize) {
    let parsed = HayroPdf::new(pdf_bytes.to_vec()).expect("hayro-syntax must parse PDF");
    assert_eq!(parsed.pages().len(), expected_pages);
    for page in parsed.pages().iter() {
        let mut iter = page.typed_operations();
        let mut count = 0usize;
        while iter.next().is_some() {
            count += 1;
        }
        assert!(count > 0, "expected non-empty page operations");
    }
}

fn extract_page_tj_bytes(pdf_bytes: &[u8], page_index: usize) -> Vec<Vec<u8>> {
    let parsed = HayroPdf::new(pdf_bytes.to_vec()).expect("hayro-syntax must parse PDF");
    let page = &parsed.pages()[page_index];
    let mut out = Vec::new();
    let mut iter = page.typed_operations();
    while let Some(op) = iter.next() {
        match op {
            TypedInstruction::ShowTexts(tj) => {
                let mut buf = Vec::new();
                for item in tj.0.iter::<hayro_syntax::object::Object<'_>>() {
                    if let hayro_syntax::object::Object::String(s) = item {
                        buf.extend_from_slice(s.as_bytes());
                    }
                }
                if !buf.is_empty() {
                    out.push(buf);
                }
            }
            TypedInstruction::ShowText(tj) => {
                out.push(tj.0.as_bytes().to_vec());
            }
            _ => {}
        }
    }
    out
}

fn register_font(
    resources: &mut ResourceRegistry,
    session: &mut IncrementalPdfSession,
    ps_name: &str,
    extra_width: u16,
) -> FontId {
    let bytes = TtfBuilder::sample(ps_name, extra_width).build();
    let hash = ContentHash::hash_bytes(&bytes);
    let fid = resources
        .register_font(FontDescriptor {
            family_name: ps_name.to_string(),
            postscript_name: ps_name.to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: hash,
            units_per_em: 1000,
        })
        .unwrap();
    session.provide_font_bytes(hash, bytes);
    fid
}

fn register_image(
    resources: &mut ResourceRegistry,
    session: &mut IncrementalPdfSession,
    format: ImageFormat,
    size: Size,
    bytes: Vec<u8>,
) -> ImageId {
    let hash = ContentHash::hash_bytes(&bytes);
    let iid = resources
        .register_image(ImageDescriptor {
            format,
            intrinsic_size: size,
            content_hash: hash,
        })
        .unwrap();
    session.provide_image_bytes(hash, bytes);
    iid
}

fn build_multi_revision_pdf(version: PdfVersion) -> Vec<u8> {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(version, *b"hlx-t06-seed-001");
    let font0 = register_font(&mut resources, &mut session, "HLXMain-Regular", 0);

    // Revision 0: 20-page document with text, vector paths, groups, links.
    let pages_r0: Vec<PageScene> = (0..20)
        .map(|i| {
            if i == 0 {
                make_rich_page(i, font0, 10, &resources)
            } else {
                make_text_page(i, font0, "ABC", &resources)
            }
        })
        .collect();
    let doc_r0 = DocumentScene::new(pages_r0, resources.clone()).unwrap();
    let patch0 = session.initialize(&doc_r0, &resources).unwrap();
    assert_eq!(patch0.revision, 0);
    assert_eq!(patch0.base_byte_offset, 0);
    assert_eq!(session.revision_count(), 0);
    assert_eq!(count_eof_markers(session.full_bytes()), 1);
    assert!(session.full_bytes().starts_with(version.header_bytes()));

    let check_rev = |session: &IncrementalPdfSession, expected_pages: usize, label: &str| {
        let bytes = session.full_bytes();
        let report = verify_xref_chain(bytes).expect("verify_xref_chain must succeed");
        assert_eq!(
            report.revision_count,
            1 + session.revision_count() as usize,
            "xref revision count mismatch at {label}"
        );
        assert_eq!(
            report.eof_marker_count,
            1 + session.revision_count() as usize,
            "%%EOF count mismatch at {label}"
        );
        assert_qpdf_check(bytes, label);
        assert_qpdf_pure_xref_streams(bytes, label);
        assert_hayro_parses_pages(bytes, expected_pages);
    };

    check_rev(&session, 20, "rev0");
    let prev_bytes_r0 = session.full_bytes().to_vec();

    // Revision 1: Edit page 10.
    let mut pages_r1 = doc_r0.pages.clone();
    pages_r1[10] = make_text_page(10, font0, "CAB 123", &resources);
    let doc_r1 = DocumentScene::new(pages_r1, resources.clone()).unwrap();
    let diff1 = diff_documents(&doc_r0, &doc_r1);
    let patch1 = session
        .apply_diff(&diff1, &doc_r1, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch1.revision, 1);
    assert_eq!(patch1.base_byte_offset as usize, prev_bytes_r0.len());
    assert!(session.full_bytes().starts_with(&prev_bytes_r0));
    assert_eq!(patch1.dirty_pages, vec![10]);
    check_rev(&session, 20, "rev1");
    let prev_bytes_r1 = session.full_bytes().to_vec();

    // Revision 2: Insert page at index 5 (21 pages total).
    let mut pages_r2 = doc_r1.pages.clone();
    pages_r2.insert(5, make_text_page(5, font0, "BCA", &resources));
    for (idx, p) in pages_r2.iter_mut().enumerate() {
        p.page_index = idx as u32;
    }
    let doc_r2 = DocumentScene::new(pages_r2, resources.clone()).unwrap();
    let diff2 = diff_documents(&doc_r1, &doc_r2);
    let patch2 = session
        .apply_diff(&diff2, &doc_r2, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch2.revision, 2);
    assert!(session.full_bytes().starts_with(&prev_bytes_r1));
    assert_eq!(session.page_count(), 21);
    check_rev(&session, 21, "rev2");
    let prev_bytes_r2 = session.full_bytes().to_vec();

    // Revision 3: Delete page at index 15 (20 pages total).
    let mut pages_r3 = doc_r2.pages.clone();
    pages_r3.remove(15);
    for (idx, p) in pages_r3.iter_mut().enumerate() {
        p.page_index = idx as u32;
    }
    let doc_r3 = DocumentScene::new(pages_r3, resources.clone()).unwrap();
    let diff3 = diff_documents(&doc_r2, &doc_r3);
    let patch3 = session
        .apply_diff(&diff3, &doc_r3, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch3.revision, 3);
    assert!(session.full_bytes().starts_with(&prev_bytes_r2));
    assert_eq!(session.page_count(), 20);
    check_rev(&session, 20, "rev3");
    let prev_bytes_r3 = session.full_bytes().to_vec();

    // Revision 4: Introduce new Unicode glyphs ('λ', '𝑎') unused in Rev 0 — must NOT re-embed font0.
    let alloc_before_r4 = session.allocator().allocated_count();
    let mut pages_r4 = doc_r3.pages.clone();
    pages_r4[2] = make_text_page(2, font0, "Aλ𝑎", &resources);
    let doc_r4 = DocumentScene::new(pages_r4, resources.clone()).unwrap();
    let diff4 = diff_documents(&doc_r3, &doc_r4);
    let patch4 = session
        .apply_diff(&diff4, &doc_r4, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch4.revision, 4);
    assert!(session.full_bytes().starts_with(&prev_bytes_r3));
    let alloc_delta_r4 = session.allocator().allocated_count() - alloc_before_r4;
    assert!(
        alloc_delta_r4 < REFS_PER_LIVE_FONT as u32,
        "Revision 4 must not re-embed font0; allocated {alloc_delta_r4} objects"
    );
    check_rev(&session, 20, "rev4");
    let prev_bytes_r4 = session.full_bytes().to_vec();

    // Revision 5: Add a brand-new font AND new images (RGBA PNG with /SMask + JPEG).
    let font1 = register_font(&mut resources, &mut session, "HLXAlt-Bold", 40);
    let png_bytes = make_rgba_png(4, 3);
    let png_id = register_image(
        &mut resources,
        &mut session,
        ImageFormat::Png,
        Size::new(4.0, 3.0).unwrap(),
        png_bytes,
    );
    let jpg_bytes = make_valid_jpeg_1x1();
    let jpg_id = register_image(
        &mut resources,
        &mut session,
        ImageFormat::Jpeg,
        Size::new(1.0, 1.0).unwrap(),
        jpg_bytes,
    );
    let mut pages_r5 = doc_r4.pages.clone();
    let items_p7 = vec![
        make_glyph_run(7001, font1, "BAC", 100.0, Color::BLACK),
        SceneItem::new(
            ItemId::from_raw(7002),
            Rect::new(72.0, 150.0, 40.0, 30.0).unwrap(),
            SpanId::from_raw(7002),
            None,
            SceneKind::Image(ImageItem {
                image_id: png_id,
                dest_rect: Rect::new(72.0, 150.0, 40.0, 30.0).unwrap(),
                transform: Transform2D::IDENTITY,
            }),
        )
        .unwrap(),
        SceneItem::new(
            ItemId::from_raw(7003),
            Rect::new(140.0, 150.0, 60.0, 45.0).unwrap(),
            SpanId::from_raw(7003),
            None,
            SceneKind::Image(ImageItem {
                image_id: jpg_id,
                dest_rect: Rect::new(140.0, 150.0, 60.0, 45.0).unwrap(),
                transform: Transform2D::rotate(0.1).unwrap(),
            }),
        )
        .unwrap(),
    ];
    pages_r5[7] = PageScene::new(7, Size::US_LETTER, items_p7, &resources).unwrap();
    let doc_r5 = DocumentScene::new(pages_r5, resources.clone()).unwrap();
    let diff5 = diff_documents(&doc_r4, &doc_r5);
    let patch5 = session
        .apply_diff(&diff5, &doc_r5, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch5.revision, 5);
    assert!(session.full_bytes().starts_with(&prev_bytes_r4));
    assert_eq!(session.font_registry().len(), 2);
    assert_eq!(session.image_registry().len(), 2);
    assert!(
        session
            .image_registry()
            .get(png_id)
            .unwrap()
            .smask_ref
            .is_some()
    );
    check_rev(&session, 20, "rev5");

    session.full_bytes().to_vec()
}

#[test]
fn multi_revision_conformance_revs_0_to_5() {
    let pdf = build_multi_revision_pdf(PdfVersion::Pdf20);
    assert!(pdf.starts_with(b"%PDF-2.0\n%\xE2\xE3\xCF\xD3\n"));
}

#[test]
fn budget_100_pages_single_paragraph_edit() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-100p-001");
    let font0 = register_font(&mut resources, &mut session, "HLXBook-Regular", 0);

    let pages: Vec<PageScene> = (0..100)
        .map(|i| make_text_page(i, font0, "ABC ABC ABC", &resources))
        .collect();
    let doc0 = DocumentScene::new(pages, resources.clone()).unwrap();
    session.initialize(&doc0, &resources).unwrap();

    let mut pages1 = doc0.pages.clone();
    pages1[50] = make_text_page(50, font0, "CBA 0123", &resources);
    let doc1 = DocumentScene::new(pages1, resources.clone()).unwrap();
    let diff = diff_documents(&doc0, &doc1);

    let start = Instant::now();
    let patch = session
        .apply_diff(&diff, &doc1, &resources)
        .unwrap()
        .unwrap();
    let elapsed = start.elapsed();

    assert_eq!(patch.dirty_pages, vec![50]);
    assert!(
        patch.appended_bytes.len() < 15_000,
        "patch size {} bytes exceeds 15 KB budget",
        patch.appended_bytes.len()
    );
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed.as_secs_f64() * 1000.0 < 5.0,
        "apply_diff took {:.3} ms, exceeding 5 ms release budget",
        elapsed.as_secs_f64() * 1000.0
    );
    let _ = elapsed;

    assert_qpdf_check(session.full_bytes(), "100p_rev1");
    assert_hayro_parses_pages(session.full_bytes(), 100);
    let report = verify_xref_chain(session.full_bytes()).unwrap();
    assert_eq!(report.revision_count, 2);
}

#[test]
fn repeated_single_page_edit_ten_times() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-rep-0001");
    let font0 = register_font(&mut resources, &mut session, "HLXEdit-Regular", 0);

    let pages: Vec<PageScene> = (0..10)
        .map(|i| make_text_page(i, font0, "A", &resources))
        .collect();
    let mut current_doc = DocumentScene::new(pages, resources.clone()).unwrap();
    session.initialize(&current_doc, &resources).unwrap();

    for rev in 1..=10u32 {
        let mut next_pages = current_doc.pages.clone();
        let text = match rev {
            10 => "CBA",
            r if r % 2 == 0 => "BB",
            _ => "AA",
        };
        next_pages[5] = make_text_page(5, font0, text, &resources);
        let next_doc = DocumentScene::new(next_pages, resources.clone()).unwrap();
        let diff = diff_documents(&current_doc, &next_doc);
        let patch = session
            .apply_diff(&diff, &next_doc, &resources)
            .unwrap()
            .unwrap();
        assert_eq!(patch.revision, u64::from(rev));
        assert_qpdf_check(session.full_bytes(), &format!("rep_rev{rev}"));
        current_doc = next_doc;
    }

    assert_eq!(session.revision_count(), 10);
    assert_eq!(count_eof_markers(session.full_bytes()), 11);
    assert!(session.dead_byte_estimate() > 0);

    let report = verify_xref_chain(session.full_bytes()).unwrap();
    assert_eq!(report.revision_count, 11);
    assert_hayro_parses_pages(session.full_bytes(), 10);

    // Revision 10 wrote "CBA" -> GIDs [0x0003, 0x0002, 0x0001].
    let tj_strings = extract_page_tj_bytes(session.full_bytes(), 5);
    assert_eq!(tj_strings, vec![vec![0x00, 0x03, 0x00, 0x02, 0x00, 0x01]]);
}

#[test]
fn determinism_and_noop_diff_and_pdf17_header() {
    let run_a = build_multi_revision_pdf(PdfVersion::Pdf20);
    let run_b = build_multi_revision_pdf(PdfVersion::Pdf20);
    assert_eq!(run_a, run_b, "identical replays must be byte-identical");

    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf17, *b"hlx-t06-v17-0001");
    let font0 = register_font(&mut resources, &mut session, "HLX17-Regular", 0);
    let doc = DocumentScene::new(
        vec![make_text_page(0, font0, "AB", &resources)],
        resources.clone(),
    )
    .unwrap();
    session.initialize(&doc, &resources).unwrap();
    assert!(
        session
            .full_bytes()
            .starts_with(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")
    );
    let len_before = session.full_bytes().len();

    let empty_diff = diff_documents(&doc, &doc);
    let res = session.apply_diff(&empty_diff, &doc, &resources).unwrap();
    assert!(res.is_none());
    assert_eq!(session.full_bytes().len(), len_before);
    assert_eq!(session.revision_count(), 0);
    assert_qpdf_check(session.full_bytes(), "pdf17_rev0");
}

#[test]
fn security_and_error_handling() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-sec-0001");
    let font0 = register_font(&mut resources, &mut session, "HLXSec-Regular", 0);
    let doc = DocumentScene::new(
        vec![make_text_page(0, font0, "A", &resources)],
        resources.clone(),
    )
    .unwrap();

    // apply_diff before initialize -> SessionNotInitialized.
    let diff = diff_documents(&doc, &doc);
    assert!(matches!(
        session.apply_diff(&diff, &doc, &resources),
        Err(PdfError::SessionNotInitialized)
    ));

    // Missing font bytes -> MissingFontData (session remains uninitialized).
    let mut missing_session = IncrementalPdfSession::new(PdfVersion::Pdf20, [0u8; 16]);
    assert!(matches!(
        missing_session.initialize(&doc, &resources),
        Err(PdfError::MissingFontData { .. })
    ));
    assert!(!missing_session.is_initialized());
    assert!(missing_session.full_bytes().is_empty());

    // Valid initialize followed by double initialize -> SessionAlreadyInitialized.
    session.initialize(&doc, &resources).unwrap();
    let valid_pdf = session.full_bytes().to_vec();
    assert!(matches!(
        session.initialize(&doc, &resources),
        Err(PdfError::SessionAlreadyInitialized)
    ));
    assert_eq!(session.full_bytes(), valid_pdf.as_slice());

    // verify_xref_chain rejects classic ASCII xref table.
    let classic = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\nxref\n0 2\n0000000000 65535 f\r\n0000000009 00000 n\r\ntrailer\n<< /Size 2 >>\nstartxref\n29\n%%EOF\n";
    assert!(matches!(
        verify_xref_chain(classic),
        Err(PdfError::InvalidXref { .. })
    ));

    // verify_xref_chain rejects off-by-one startxref offset.
    let mut bad_startxref = valid_pdf.clone();
    let pos = bad_startxref
        .windows(9)
        .rposition(|w| w == b"startxref")
        .unwrap();
    let tail = String::from_utf8_lossy(&bad_startxref[pos..]).to_string();
    let mut lines = tail.lines();
    let _ = lines.next();
    let orig_offset: u64 = lines.next().unwrap().parse().unwrap();
    bad_startxref.truncate(pos);
    bad_startxref.extend_from_slice(format!("startxref\n{}\n%%EOF\n", orig_offset + 1).as_bytes());
    assert!(matches!(
        verify_xref_chain(&bad_startxref),
        Err(PdfError::InvalidXref { .. })
    ));

    // verify_xref_chain rejects cyclic /Prev chain.
    let mut cyclic = valid_pdf.clone();
    let cyclic_xref_offset = cyclic.len();
    let mut raw_row = Vec::with_capacity(7);
    raw_row.push(1u8);
    raw_row.extend_from_slice(&(cyclic_xref_offset as u32).to_be_bytes());
    raw_row.extend_from_slice(&0u16.to_be_bytes());
    let comp = compress_to_vec_zlib(&raw_row, 6);
    cyclic.extend_from_slice(
        format!(
            "999 0 obj\n<</Type /XRef/Size 1000/Root 1 0 R/Prev {cyclic_xref_offset}/W [1 4 2]/Index [999 1]/Filter /FlateDecode/Length {}>>\nstream\n",
            comp.len()
        )
        .as_bytes(),
    );
    cyclic.extend_from_slice(&comp);
    cyclic.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{cyclic_xref_offset}\n%%EOF\n").as_bytes(),
    );
    assert!(matches!(
        verify_xref_chain(&cyclic),
        Err(PdfError::XrefCycleDetected { .. })
    ));

    // verify_xref_chain rejects truncated/corrupted Flate stream.
    let mut corrupt_flate = valid_pdf;
    let stream_pos = corrupt_flate
        .windows(8)
        .rposition(|w| w == b"\nstream\n")
        .unwrap()
        + 8;
    corrupt_flate[stream_pos] ^= 0xFF;
    assert!(matches!(
        verify_xref_chain(&corrupt_flate),
        Err(PdfError::StreamDecompressionFailed { .. })
    ));
}

#[test]
fn images_without_readable_data_become_placeholders() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-img-0001");
    let font0 = register_font(&mut resources, &mut session, "HLXImg-Regular", 0);

    // One image gets its bytes late, the other one is not a PNG.
    let good = make_rgba_png(2, 2);
    let late_hash = ContentHash::hash_bytes(&good);
    let late = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size {
                width: 2.0,
                height: 2.0,
            },
            content_hash: late_hash,
        })
        .unwrap();
    let corrupt = register_image(
        &mut resources,
        &mut session,
        ImageFormat::Png,
        Size {
            width: 2.0,
            height: 2.0,
        },
        b"not a png".to_vec(),
    );

    let image_page = |index: u32, image_id: ImageId, resources: &ResourceRegistry| {
        let rect = Rect::new(72.0, 72.0, 100.0, 100.0).unwrap();
        let item = SceneItem::new(
            ItemId::from_raw(u64::from(index) * 100 + 7),
            rect,
            SpanId::from_raw(1),
            None,
            SceneKind::Image(ImageItem {
                image_id,
                dest_rect: rect,
                transform: Transform2D::IDENTITY,
            }),
        )
        .unwrap();
        PageScene::new(index, Size::US_LETTER, vec![item], resources).unwrap()
    };
    let doc0 = DocumentScene::new(
        vec![
            image_page(0, late, &resources),
            image_page(1, corrupt, &resources),
            make_text_page(2, font0, "ABC", &resources),
        ],
        resources.clone(),
    )
    .unwrap();
    session.initialize(&doc0, &resources).unwrap();
    assert_qpdf_check(session.full_bytes(), "placeholder_rev0");
    assert_hayro_parses_pages(session.full_bytes(), 3);
    let failed: Vec<ImageId> = session
        .image_failures(&resources)
        .iter()
        .map(|f| f.image_id)
        .collect();
    assert_eq!(failed, vec![late, corrupt]);

    // Nothing changed: no revision, and the failures remain.
    let diff = diff_documents(&doc0, &doc0);
    assert!(
        session
            .apply_diff(&diff, &doc0, &resources)
            .unwrap()
            .is_none()
    );
    assert_eq!(session.image_failures(&resources).len(), 2);

    // The missing bytes arrive: the page that shows the image is written again.
    session.provide_image_bytes(late_hash, good);
    // An update that fails keeps the placeholder and its failure.
    let mut wrong = diff.clone();
    wrong.removed_pages = vec![2, 2];
    let mut fewer = doc0.clone();
    fewer.pages.truncate(1);
    assert!(session.apply_diff(&wrong, &fewer, &resources).is_err());
    assert_eq!(session.image_failures(&resources).len(), 2);
    let patch = session
        .apply_diff(&diff, &doc0, &resources)
        .unwrap()
        .unwrap();
    assert_eq!(patch.dirty_pages, vec![0]);
    let failures = session.image_failures(&resources);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].image_id, corrupt);
    assert_eq!(failures[0].reason, "missing PNG signature");
    assert_qpdf_check(session.full_bytes(), "placeholder_rev1");

    let compacted = session.compact_in_place(&doc0, &resources).unwrap();
    assert_eq!(session.image_failures(&resources), failures);
    assert_qpdf_check(&compacted, "placeholder_compacted");
}

#[test]
fn image_data_that_no_page_needs_adds_no_revision() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-img-0002");
    let font = register_font(&mut resources, &mut session, "HLXImg-Regular", 0);
    let good = make_rgba_png(2, 2);
    let late_hash = ContentHash::hash_bytes(&good);
    let late = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size {
                width: 2.0,
                height: 2.0,
            },
            content_hash: late_hash,
        })
        .unwrap();
    let rect = Rect::new(72.0, 72.0, 100.0, 100.0).unwrap();
    let image = SceneItem::new(
        ItemId::from_raw(7),
        rect,
        SpanId::from_raw(1),
        None,
        SceneKind::Image(ImageItem {
            image_id: late,
            dest_rect: rect,
            transform: Transform2D::IDENTITY,
        }),
    )
    .unwrap();
    let with_image = DocumentScene::new(
        vec![PageScene::new(0, Size::US_LETTER, vec![image], &resources).unwrap()],
        resources.clone(),
    )
    .unwrap();
    let without = DocumentScene::new(
        vec![make_text_page(0, font, "ABC", &resources)],
        resources.clone(),
    )
    .unwrap();

    session.initialize(&with_image, &resources).unwrap();
    session
        .apply_diff(&diff_documents(&with_image, &without), &without, &resources)
        .unwrap()
        .unwrap();
    session.provide_image_bytes(late_hash, good);
    for _ in 0..2 {
        let same = diff_documents(&without, &without);
        let patch = session.apply_diff(&same, &without, &resources).unwrap();
        assert!(patch.is_none());
    }

    // When the figure comes back, it is the image and not the old placeholder.
    let back = diff_documents(&without, &with_image);
    let patch = session.apply_diff(&back, &with_image, &resources).unwrap();
    assert!(patch.unwrap().appended_bytes.len() > 300);
    assert!(session.image_failures(&resources).is_empty());
    assert_qpdf_check(session.full_bytes(), "placeholder_returns");
}

/// A page of one glyph that the font's own `cmap` does not name.
fn make_ligature_page(font: FontId, cluster: &str, resources: &ResourceRegistry) -> PageScene {
    let mut item = make_glyph_run(1, font, "AB", 100.0, Color::BLACK);
    if let SceneKind::GlyphRun(run) = &mut item.kind {
        run.glyphs[1].glyph_id = 0x0B;
        run.glyphs[1].unicode_cluster = cluster.to_string();
    }
    PageScene::new(0, Size::US_LETTER, vec![item], resources).unwrap()
}

/// Contents of all streams with zlib, as text.
fn inflated_streams(pdf: &[u8]) -> Vec<String> {
    let starts = pdf.windows(8).enumerate();
    starts
        .filter(|(_, window)| window == b"\nstream\n")
        .filter_map(|(at, _)| {
            let rest = &pdf[at + 8..];
            let end = rest.windows(9).position(|window| window == b"endstream")?;
            let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&rest[..end]).ok()?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        })
        .collect()
}

#[test]
fn texts_of_shaped_glyphs_reach_tounicode() {
    let mut resources = ResourceRegistry::new();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, *b"hlx-t06-txt-0001");
    let font = register_font(&mut resources, &mut session, "HLXText-Regular", 0);
    let documents: Vec<DocumentScene> = [
        make_text_page(0, font, "AB", &resources),
        make_ligature_page(font, "ffi", &resources),
        make_ligature_page(font, "x", &resources),
    ]
    .into_iter()
    .map(|page| DocumentScene::new(vec![page], resources.clone()).unwrap())
    .collect();

    session.initialize(&documents[0], &resources).unwrap();
    let refs = session.font_registry().refs(font).unwrap();
    let header = format!("\n{} 0 obj", refs.tounicode_ref.get());
    let count = |bytes: &[u8]| {
        bytes
            .windows(header.len())
            .filter(|window| *window == header.as_bytes())
            .count()
    };
    assert_eq!(count(session.full_bytes()), 1);

    let mut lengths = Vec::new();
    for pair in documents.windows(2) {
        let diff = diff_documents(&pair[0], &pair[1]);
        session.apply_diff(&diff, &pair[1], &resources).unwrap();
        lengths.push(count(session.full_bytes()));
    }
    // Written again for the new glyph only; the first text of a glyph stays, and a page on which it
    // has another one says so.
    assert_eq!(lengths, [2, 2]);
    let streams = inflated_streams(session.full_bytes());
    let spans: Vec<&String> = streams
        .iter()
        .filter(|text| text.contains("/Span"))
        .collect();
    assert_eq!(spans.len(), 1);
    assert!(spans[0].contains("/ActualText(x)"), "{}", spans[0]);
    let cmap = session
        .font_registry()
        .get(font)
        .unwrap()
        .build_tounicode_cmap();
    assert!(cmap.contains("<000B> <006600660069>"), "{cmap}");
    assert!(cmap.contains("<0001> <0041>"), "{cmap}");
    assert_qpdf_check(session.full_bytes(), "shaped_texts");
}
