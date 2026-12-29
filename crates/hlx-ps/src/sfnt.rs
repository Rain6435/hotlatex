//! TrueType fonts whose glyphs come one by one, beside the font file.

/// Glyphs that one glyph may consist of.
const MAX_PARTS: usize = 256;

/// `font` with the glyph `first`, and those it consists of, from `find` in place of its own.
pub(crate) fn with_glyphs(
    font: &[u8],
    first: u16,
    find: &dyn Fn(u16) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut glyphs = std::collections::BTreeMap::new();
    let mut waiting = vec![first];
    while let Some(number) = waiting.pop() {
        if glyphs.len() >= MAX_PARTS || glyphs.contains_key(&number) {
            continue;
        }
        let Some(data) = find(number) else {
            continue;
        };
        waiting.extend(parts(&data));
        glyphs.insert(number, data);
    }

    let count = usize::from(short(font, 4)?);
    let mut tables = Vec::new();
    for index in 0..count {
        let at = 12 + 16 * index;
        let (tag, offset) = (font.get(at..at + 4)?, long(font, at + 8)?);
        let length = long(font, at + 12)?;
        if tag != b"glyf" && tag != b"loca" {
            // The last tables of an incomplete font may be cut off.
            let end = offset.saturating_add(length).min(font.len());
            let data = font.get(offset..end).unwrap_or_default();
            tables.push((tag, data.to_vec()));
        }
    }
    let table = |tag: &[u8]| tables.iter().position(|(name, _)| *name == tag);
    let glyph_count = short(&tables.get(table(b"maxp")?)?.1, 4)?;
    let head = table(b"head")?;
    // Offsets of four bytes.
    tables[head].1.get_mut(50..52)?.copy_from_slice(&[0, 1]);

    let (mut data, mut places) = (Vec::new(), Vec::new());
    for number in 0..=glyph_count {
        places.extend(u32::try_from(data.len()).ok()?.to_be_bytes());
        if let Some(glyph) = glyphs.get(&number) {
            data.extend(glyph);
            data.resize(data.len().next_multiple_of(4), 0);
        }
    }
    tables.push((b"glyf", data));
    tables.push((b"loca", places));
    tables.sort();

    let mut result = vec![0, 1, 0, 0];
    result.extend(u16::try_from(tables.len()).ok()?.to_be_bytes());
    result.extend([0; 6]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        result.extend(*tag);
        result.extend([0; 4]);
        result.extend(u32::try_from(offset).ok()?.to_be_bytes());
        result.extend(u32::try_from(data.len()).ok()?.to_be_bytes());
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        result.extend(data);
        result.resize(result.len().next_multiple_of(4), 0);
    }
    Some(result)
}

/// The glyphs that a composite glyph consists of.
fn parts(glyph: &[u8]) -> Vec<u16> {
    let mut parts = Vec::new();
    // A negative number of contours marks them.
    if short(glyph, 0).is_none_or(|contours| contours < 0x8000) {
        return parts;
    }
    let mut at = 10;
    while let (Some(flags), Some(number)) = (short(glyph, at), short(glyph, at + 2)) {
        parts.push(number);
        at += if flags & 1 != 0 { 8 } else { 6 };
        at += match flags {
            _ if flags & 0x08 != 0 => 2,
            _ if flags & 0x40 != 0 => 4,
            _ if flags & 0x80 != 0 => 8,
            _ => 0,
        };
        if flags & 0x20 == 0 || parts.len() >= MAX_PARTS {
            break;
        }
    }
    parts
}

fn short(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn long(bytes: &[u8], at: usize) -> Option<usize> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}
