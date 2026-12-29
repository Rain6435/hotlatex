//! Builds OpenType files from Type 1 fonts, fonts of pictures and members of font collections, because PDF
//! embedding works on single OpenType fonts.

use std::collections::BTreeMap;

use read_fonts::model::glyph::outline::PathSink;
use read_fonts::ps::agl;
use read_fonts::ps::type1::Type1Font;
use ttf_parser::RawFace;

use super::pk::PkFont;

/// Font converted to OpenType.
#[derive(Debug)]
pub(crate) struct ConvertedFont {
    pub(crate) bytes: Vec<u8>,
    /// Glyph names in glyph order.
    pub(crate) glyph_names: Vec<String>,
    /// Glyph per character code in the font's own encoding; 0 where there is none.
    pub(crate) encoding: Vec<u16>,
    /// Glyph that was the first one in the file. It changed places with `.notdef`.
    pub(crate) first_glyph: u16,
}

/// Converts a Type 1 font (PFA or PFB) to OpenType with CFF outlines, sheared by `slant` and
/// stretched by `extend`. Hints are dropped.
pub(crate) fn from_type1(data: &[u8], slant: f32, extend: f32) -> Option<ConvertedFont> {
    let font = Type1Font::new(data).ok()?;
    let glyph_count = u16::try_from(font.num_glyphs()).ok().filter(|n| *n > 0)?;
    let units_per_em = u16::try_from(font.upem())
        .ok()
        .filter(|upem| (16..=16384).contains(upem))?;

    let mut glyphs = Glyphs::default();
    for gid in 0..u32::from(glyph_count) {
        let gid = read_fonts::types::GlyphId::new(gid);
        let mut pen = CharstringPen::new(slant, extend);
        // A damaged glyph is left blank rather than losing the whole font.
        let advance = match font.draw(gid, None, &mut pen) {
            Ok(advance) => advance.unwrap_or(0.0) * extend,
            Err(_) => {
                pen = CharstringPen::new(slant, extend);
                0.0
            }
        };
        glyphs.push(font.glyph_name(gid).unwrap_or(".notdef"), advance, pen);
    }

    let mut unicode = BTreeMap::new();
    for (gid, name) in glyphs.names.iter().enumerate().skip(1) {
        if let Some(ch) = agl::name_to_char(name) {
            // `A` wins over variants such as `A.alt`.
            let slot = unicode.entry(u32::from(ch)).or_insert(gid as u16);
            if !name.contains('.') && glyphs.names[usize::from(*slot)].contains('.') {
                *slot = gid as u16;
            }
        }
    }

    let encoding = (0..=255)
        .map(|code| {
            let gid = font.encoding().and_then(|encoding| encoding.map(code));
            gid.and_then(|gid| u16::try_from(gid.to_u32()).ok())
                .filter(|gid| *gid < glyph_count)
                .unwrap_or(0)
        })
        .collect();

    let mut ps_name: String = font
        .name()
        .unwrap_or("Type1Font")
        .chars()
        .filter(char::is_ascii_graphic)
        .take(63)
        .collect();
    if slant != 0.0 {
        ps_name.push_str("-Slanted");
    }
    if extend != 1.0 {
        ps_name.push_str("-Extended");
    }
    let italic_angle = font.italic_angle() as f32 - slant.atan().to_degrees();
    let name_table = name_table(&[
        (0, font.notice().unwrap_or_default()),
        (1, font.family_name().unwrap_or(&ps_name)),
        (4, font.full_name().unwrap_or(&ps_name)),
        (6, &ps_name),
    ]);
    let post_table = post_table(italic_angle, font.is_fixed_pitch());
    Some(ConvertedFont {
        bytes: glyphs.sfnt(&ps_name, units_per_em, &unicode, name_table, post_table),
        glyph_names: glyphs.names,
        encoding,
        first_glyph: u16::try_from(
            font.remapped_gid(read_fonts::types::GlyphId::NOTDEF)
                .to_u32(),
        )
        .unwrap_or(0),
    })
}

/// Converts a font of pictures (PK) to OpenType with CFF outlines along the edges of the dots.
/// Its codes for letters and digits are taken for ASCII.
pub(crate) fn from_pk(data: &[u8], name: &str) -> Option<ConvertedFont> {
    const UNITS_PER_EM: u16 = 1000;
    let font = PkFont::parse(data)?;
    let scale = f32::from(UNITS_PER_EM) / font.dots_per_em;
    let mut glyphs = Glyphs::default();
    glyphs.push(".notdef", 0.0, CharstringPen::new(0.0, 1.0));
    let mut encoding = vec![0; 256];
    let mut unicode = BTreeMap::new();
    for ((code, picture), gid) in font.characters.iter().zip(1u16..) {
        let mut pen = CharstringPen::new(0.0, 1.0);
        picture.draw(scale, &mut pen);
        let glyph_name = if code.is_ascii_alphanumeric() {
            unicode.insert(u32::from(*code), gid);
            format!("uni{code:04X}")
        } else {
            format!("char{code}")
        };
        glyphs.push(&glyph_name, picture.advance * f32::from(UNITS_PER_EM), pen);
        encoding[usize::from(*code)] = gid;
    }
    let name_table = name_table(&[(1, name), (4, name), (6, name)]);
    Some(ConvertedFont {
        bytes: glyphs.sfnt(
            name,
            UNITS_PER_EM,
            &unicode,
            name_table,
            post_table(0.0, false),
        ),
        glyph_names: glyphs.names,
        encoding,
        first_glyph: 0,
    })
}

/// Glyphs of a new font, in their order.
#[derive(Default)]
struct Glyphs {
    names: Vec<String>,
    advances: Vec<u16>,
    charstrings: Vec<Vec<u8>>,
    bounds: Bounds,
}

impl Glyphs {
    fn push(&mut self, name: &str, advance: f32, pen: CharstringPen) {
        self.bounds.include(&pen.bounds);
        self.advances
            .push(advance.round().clamp(0.0, f32::from(u16::MAX)) as u16);
        self.charstrings.push(pen.finish(advance));
        self.names.push(name.to_owned());
    }

    fn sfnt(
        &self,
        ps_name: &str,
        units_per_em: u16,
        unicode: &BTreeMap<u32, u16>,
        name_table: Vec<u8>,
        post_table: Vec<u8>,
    ) -> Vec<u8> {
        let bbox = self.bounds.rounded();
        let glyph_count = self.names.len() as u16;
        let cff = cff_table(ps_name, bbox, &self.names, &self.charstrings);
        let tables = vec![
            (*b"CFF ", cff),
            (*b"cmap", cmap_table(unicode)),
            (*b"head", head_table(units_per_em, bbox)),
            (*b"hhea", hhea_table(bbox, &self.advances)),
            (
                *b"hmtx",
                self.advances
                    .iter()
                    .flat_map(|advance| [advance.to_be_bytes(), [0, 0]].concat())
                    .collect(),
            ),
            (
                *b"maxp",
                [&0x5000u32.to_be_bytes()[..], &glyph_count.to_be_bytes()].concat(),
            ),
            (*b"name", name_table),
            (*b"post", post_table),
        ];
        build_sfnt(*b"OTTO", tables)
    }
}

/// Copies one member of a font collection into a file of its own.
pub(crate) fn from_collection(data: &[u8], index: u32) -> Option<Vec<u8>> {
    let face = RawFace::parse(data, index).ok()?;
    let mut tables = Vec::new();
    for record in face.table_records {
        let start = record.offset as usize;
        let table = data.get(start..start.checked_add(record.length as usize)?)?;
        tables.push((record.tag.to_bytes(), table.to_vec()));
    }
    let is_cff = tables.iter().any(|(tag, _)| tag == b"CFF ");
    let flavor = if is_cff { *b"OTTO" } else { [0, 1, 0, 0] };
    Some(build_sfnt(flavor, tables))
}

fn build_sfnt(flavor: [u8; 4], mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let entry_selector = count.max(1).ilog2() as u16;
    let search_range = 16u16 << entry_selector;
    let mut out = flavor.to_vec();
    for value in [
        count,
        search_range,
        entry_selector,
        (count * 16).saturating_sub(search_range),
    ] {
        out.extend(value.to_be_bytes());
    }
    let mut offset = 12 + 16 * tables.len();
    let mut head_offset = None;
    for (tag, data) in &mut tables {
        if tag == b"head" && data.len() >= 12 {
            data[8..12].fill(0);
            head_offset = Some(offset);
        }
        out.extend(*tag);
        out.extend(checksum(data).to_be_bytes());
        out.extend((offset as u32).to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    if let Some(head) = head_offset {
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

// ---------------------------------------------------------------------------
// OpenType tables
// ---------------------------------------------------------------------------

fn head_table(units_per_em: u16, bbox: [i16; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend([0, 1, 0, 0, 0, 1, 0, 0]);
    out.extend([0; 4]); // checksum adjustment
    out.extend(0x5F0F_3CF5u32.to_be_bytes());
    out.extend(3u16.to_be_bytes());
    out.extend(units_per_em.to_be_bytes());
    out.extend([0; 16]); // timestamps, left empty to keep the output deterministic
    out.extend(bbox.iter().flat_map(|v| v.to_be_bytes()));
    out.extend([0, 0, 0, 3, 0, 2, 0, 0, 0, 0]);
    out
}

fn hhea_table([x_min, y_min, x_max, y_max]: [i16; 4], advances: &[u16]) -> Vec<u8> {
    let mut out = vec![0, 1, 0, 0];
    out.extend(y_max.to_be_bytes());
    out.extend(y_min.min(0).to_be_bytes());
    out.extend([0, 0]);
    out.extend(advances.iter().max().copied().unwrap_or(0).to_be_bytes());
    out.extend(x_min.to_be_bytes());
    out.extend([0, 0]);
    out.extend(x_max.to_be_bytes());
    out.extend([0, 1]);
    out.extend([0; 14]);
    out.extend((advances.len() as u16).to_be_bytes());
    out
}

fn post_table(italic_angle: f32, fixed_pitch: bool) -> Vec<u8> {
    let mut out = vec![0, 3, 0, 0];
    out.extend(((italic_angle * 65536.0) as i32).to_be_bytes());
    out.extend([0; 4]);
    out.extend(u32::from(fixed_pitch).to_be_bytes());
    out.extend([0; 16]);
    out
}

fn name_table(names: &[(u16, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [0, names.len() as u16, 6 + 12 * names.len() as u16] {
        out.extend(value.to_be_bytes());
    }
    let mut strings: Vec<u8> = Vec::new();
    for (id, text) in names {
        let encoded: Vec<u8> = text
            .encode_utf16()
            .take(4096)
            .flat_map(u16::to_be_bytes)
            .collect();
        for value in [3, 1, 0x409, *id, encoded.len() as u16, strings.len() as u16] {
            out.extend(value.to_be_bytes());
        }
        strings.extend(encoded);
    }
    out.extend(strings);
    out
}

/// Writes a format 12 `cmap`, which covers all of Unicode.
fn cmap_table(unicode: &BTreeMap<u32, u16>) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [0u16, 1, 3, 10] {
        out.extend(value.to_be_bytes());
    }
    out.extend(12u32.to_be_bytes());
    out.extend([0, 12, 0, 0]);
    let groups = unicode.len() as u32;
    for value in [16 + 12 * groups, 0, groups] {
        out.extend(value.to_be_bytes());
    }
    for (&ch, &gid) in unicode {
        for value in [ch, ch, u32::from(gid)] {
            out.extend(value.to_be_bytes());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// CFF
// ---------------------------------------------------------------------------

/// Number of predefined CFF strings; string identifiers of a font start after them.
const STANDARD_STRINGS: u16 = 391;

fn cff_table(ps_name: &str, bbox: [i16; 4], names: &[String], charstrings: &[Vec<u8>]) -> Vec<u8> {
    let header = [1, 0, 4, 4];
    let name_index = cff_index(&[ps_name.as_bytes().to_vec()]);
    let strings: Vec<Vec<u8>> = names[1..].iter().map(|n| n.as_bytes().to_vec()).collect();
    let string_index = cff_index(&strings);
    let global_subrs = cff_index(&[]);
    let mut charset = vec![0];
    for index in 0..strings.len() as u16 {
        charset.extend((STANDARD_STRINGS + index).to_be_bytes());
    }
    let charstring_index = cff_index(charstrings);
    // defaultWidthX and nominalWidthX are 0, so every charstring states its full width.
    let private = [139, 20, 139, 21];

    // Offsets have a fixed length, so the size of the top dictionary does not depend on them.
    let top_dict = |charset_at: usize, charstrings_at: usize, private_at: usize| {
        let mut dict = Vec::new();
        for value in bbox {
            push_dict_int(&mut dict, i32::from(value));
        }
        dict.push(5);
        push_dict_int(&mut dict, charset_at as i32);
        dict.push(15);
        push_dict_int(&mut dict, charstrings_at as i32);
        dict.push(17);
        push_dict_int(&mut dict, private.len() as i32);
        push_dict_int(&mut dict, private_at as i32);
        dict.push(18);
        cff_index(&[dict])
    };
    let charset_at = header.len()
        + name_index.len()
        + top_dict(0, 0, 0).len()
        + string_index.len()
        + global_subrs.len();
    let charstrings_at = charset_at + charset.len();
    let private_at = charstrings_at + charstring_index.len();
    [
        &header[..],
        &name_index,
        &top_dict(charset_at, charstrings_at, private_at),
        &string_index,
        &global_subrs,
        &charset,
        &charstring_index,
        &private,
    ]
    .concat()
}

fn cff_index(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = (items.len() as u16).to_be_bytes().to_vec();
    if items.is_empty() {
        return out;
    }
    out.push(4);
    let mut offset = 1u32;
    out.extend(offset.to_be_bytes());
    for item in items {
        offset += item.len() as u32;
        out.extend(offset.to_be_bytes());
    }
    out.extend(items.iter().flatten());
    out
}

fn push_dict_int(out: &mut Vec<u8>, value: i32) {
    out.push(29);
    out.extend(value.to_be_bytes());
}

/// Largest number of operands on the Type 2 charstring stack.
const MAX_OPERANDS: usize = 48;

const R_LINE_TO: u8 = 5;
const RR_CURVE_TO: u8 = 8;
const END_CHAR: u8 = 14;
const R_MOVE_TO: u8 = 21;

/// Records an outline as a Type 2 charstring.
struct CharstringPen {
    slant: f32,
    extend: f32,
    /// Current point in 16.16 fixed point.
    at: [i32; 2],
    body: Vec<u8>,
    operands: Vec<i32>,
    operator: u8,
    bounds: Bounds,
}

impl CharstringPen {
    fn new(slant: f32, extend: f32) -> Self {
        Self {
            slant,
            extend,
            at: [0; 2],
            body: Vec::new(),
            operands: Vec::new(),
            operator: END_CHAR,
            bounds: Bounds::default(),
        }
    }

    fn segment(&mut self, operator: u8, points: &[[f32; 2]]) {
        let full = self.operands.len() + 2 * points.len() > MAX_OPERANDS;
        if operator != self.operator || operator == R_MOVE_TO || full {
            self.flush();
            self.operator = operator;
        }
        for &[x, y] in points {
            let point = [x * self.extend + y * self.slant, y];
            self.bounds.add(point);
            let fixed = point.map(|v| (v * 65536.0).round() as i32);
            for (axis, target) in fixed.into_iter().enumerate() {
                self.operands.push(target.wrapping_sub(self.at[axis]));
                self.at[axis] = target;
            }
        }
    }

    fn flush(&mut self) {
        if self.operands.is_empty() {
            return;
        }
        for &value in &self.operands {
            push_charstring_number(&mut self.body, value);
        }
        self.operands.clear();
        self.body.push(self.operator);
    }

    fn finish(mut self, advance: f32) -> Vec<u8> {
        self.flush();
        // The width precedes the operands of the first operator, which is a move or `endchar`.
        let mut out = Vec::new();
        push_charstring_number(&mut out, (advance * 65536.0).round() as i32);
        out.extend(self.body);
        out.push(END_CHAR);
        out
    }
}

impl PathSink for CharstringPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.segment(R_MOVE_TO, &[[x, y]]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.segment(R_LINE_TO, &[[x, y]]);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        // Type 1 outlines have no quadratic curves; a line keeps the outline closed.
        let _ = (cx0, cy0);
        self.line_to(x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.segment(RR_CURVE_TO, &[[cx0, cy0], [cx1, cy1], [x, y]]);
    }

    fn close(&mut self) {}
}

/// Appends a 16.16 fixed-point number in the shortest form.
fn push_charstring_number(out: &mut Vec<u8>, value: i32) {
    if value & 0xFFFF != 0 {
        out.push(255);
        out.extend(value.to_be_bytes());
        return;
    }
    let int = value >> 16;
    match int {
        -107..=107 => out.push((int + 139) as u8),
        108..=1131 => {
            let rest = int - 108;
            out.extend([(rest >> 8) as u8 + 247, rest as u8]);
        }
        -1131..=-108 => {
            let rest = -int - 108;
            out.extend([(rest >> 8) as u8 + 251, rest as u8]);
        }
        _ => {
            out.push(28);
            out.extend((int as i16).to_be_bytes());
        }
    }
}

/// Smallest box around a set of points.
#[derive(Debug, Clone, Copy, Default)]
struct Bounds(Option<[f32; 4]>);

impl Bounds {
    fn add(&mut self, [x, y]: [f32; 2]) {
        let [x0, y0, x1, y1] = self.0.unwrap_or([x, y, x, y]);
        self.0 = Some([x0.min(x), y0.min(y), x1.max(x), y1.max(y)]);
    }

    fn include(&mut self, other: &Self) {
        if let Some([x0, y0, x1, y1]) = other.0 {
            self.add([x0, y0]);
            self.add([x1, y1]);
        }
    }

    fn rounded(self) -> [i16; 4] {
        let [x0, y0, x1, y1] = self.0.unwrap_or_default();
        [x0.floor(), y0.floor(), x1.ceil(), y1.ceil()].map(|v| v as i16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charstring_numbers_round_trip_through_a_cff_parser() {
        // A tiny font whose outline uses every number form.
        let mut pen = CharstringPen::new(0.0, 1.0);
        pen.move_to(-107.0, 107.0);
        pen.line_to(108.0, -1131.0);
        pen.line_to(1500.0, 3000.0);
        pen.curve_to(1500.5, 10.25, -20.0, 30.0, 40.0, -50.0);
        pen.line_to(0.0, 0.0);
        let charstrings = vec![CharstringPen::new(0.0, 1.0).finish(0.0), pen.finish(700.0)];
        let names = [".notdef", "A"].map(str::to_owned);
        let cff = cff_table("Test", [0, 0, 1000, 1000], &names, &charstrings);
        let table = ttf_parser::cff::Table::parse(&cff).unwrap();
        assert_eq!(table.number_of_glyphs(), 2);
        assert_eq!(table.glyph_name(ttf_parser::GlyphId(1)), Some("A"));
        assert_eq!(table.glyph_width(ttf_parser::GlyphId(1)), Some(700));
        let mut path = Path::default();
        table.outline(ttf_parser::GlyphId(1), &mut path).unwrap();
        assert_eq!(
            path.0,
            [
                [-107.0, 107.0],
                [108.0, -1131.0],
                [1500.0, 3000.0],
                [1500.5, 10.25],
                [-20.0, 30.0],
                [40.0, -50.0],
                [0.0, 0.0],
            ]
        );
    }

    #[test]
    fn malformed_fonts_are_rejected() {
        assert!(from_type1(b"", 0.0, 1.0).is_none());
        assert!(from_type1(b"%!PS-AdobeFont-1.0: Broken", 0.0, 1.0).is_none());
        assert!(from_collection(b"ttcf", 0).is_none());
        assert!(from_pk(&[247, 89, 0], "x").is_none());
    }

    #[derive(Default)]
    struct Path(Vec<[f32; 2]>);

    impl ttf_parser::OutlineBuilder for Path {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push([x, y]);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.push([x, y]);
        }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            self.0.extend([[x1, y1], [x, y]]);
        }
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            self.0.extend([[x1, y1], [x2, y2], [x, y]]);
        }
        fn close(&mut self) {}
    }
}
