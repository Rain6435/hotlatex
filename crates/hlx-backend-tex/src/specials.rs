//! Parsers for the argument syntax of `color`, `papersize` and `pdf:` specials.

#![forbid(unsafe_code)]

use hlx_scene::{Color, LinkBorder, LinkTarget, PageScene, ResourceRegistry, SceneItem, SceneKind};

use crate::error::TexBridgeError;
use crate::pdf_literal::{is_delimiter, is_space, parse_number};
use crate::pdf_objects::{Entries, find_entry, parse_entries};

/// Named destinations (`pdf:dest`) mapped to `(0-based page, distance from page top in pt)`.
pub type DestinationTable = std::collections::BTreeMap<String, (u32, f64)>;

/// Resolves every [`LinkTarget::NamedDest`] in `page` that `destinations` maps to an existing page
/// into [`LinkTarget::InternalPage`].
///
/// Returns the rewritten page with recomputed hashes, or `None` if no link could be resolved.
/// Unknown destinations are left untouched.
pub fn resolve_named_links(
    page: &PageScene,
    destinations: &DestinationTable,
    page_count: u32,
    resources: &ResourceRegistry,
) -> Result<Option<PageScene>, TexBridgeError> {
    let lookup = |target: &LinkTarget| find_target(target, destinations, page_count);
    if !any_link(&page.items, &lookup) {
        return Ok(None);
    }
    let mut resolved = page.clone();
    rewrite_links(&mut resolved.items, &lookup);
    resolved.recompute_hashes(resources)?;
    Ok(Some(resolved))
}

fn find_target(
    target: &LinkTarget,
    destinations: &DestinationTable,
    page_count: u32,
) -> Option<LinkTarget> {
    match target {
        LinkTarget::NamedDest(name) => destinations
            .get(name)
            .filter(|(page, _)| *page < page_count)
            .map(|&(page, y_pt)| LinkTarget::InternalPage { page, y_pt }),
        LinkTarget::InternalPage { .. } | LinkTarget::ExternalUri(_) => None,
    }
}

/// Whether [`resolve_named_links`] would turn `page` into `linked` again.
pub(crate) fn links_are_current(
    page: &PageScene,
    linked: &PageScene,
    destinations: &DestinationTable,
    page_count: u32,
) -> bool {
    fn same(raw: &[SceneItem], linked: &[SceneItem], lookup: &Lookup<'_>) -> bool {
        raw.iter()
            .zip(linked)
            .all(|(raw, linked)| match (&raw.kind, &linked.kind) {
                (SceneKind::LinkAnnotation(raw), SceneKind::LinkAnnotation(linked)) => {
                    lookup(&raw.target).as_ref().unwrap_or(&raw.target) == &linked.target
                }
                (SceneKind::Group(raw), SceneKind::Group(linked)) => {
                    same(&raw.children, &linked.children, lookup)
                }
                _ => true,
            })
    }
    type Lookup<'a> = dyn Fn(&LinkTarget) -> Option<LinkTarget> + 'a;
    same(&page.items, &linked.items, &|target| {
        find_target(target, destinations, page_count)
    })
}

/// Whether `page` has links that depend on where named destinations are.
pub(crate) fn has_named_links(page: &PageScene) -> bool {
    any_link(&page.items, &|target| {
        matches!(target, LinkTarget::NamedDest(_)).then(|| target.clone())
    })
}

fn any_link(items: &[SceneItem], lookup: &impl Fn(&LinkTarget) -> Option<LinkTarget>) -> bool {
    items.iter().any(|item| match &item.kind {
        SceneKind::LinkAnnotation(link) => lookup(&link.target).is_some(),
        SceneKind::Group(group) => any_link(&group.children, lookup),
        SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::Image(_) => false,
    })
}

fn rewrite_links(items: &mut [SceneItem], lookup: &impl Fn(&LinkTarget) -> Option<LinkTarget>) {
    for item in items {
        match &mut item.kind {
            SceneKind::LinkAnnotation(link) => {
                if let Some(target) = lookup(&link.target) {
                    link.target = target;
                }
            }
            SceneKind::Group(group) => rewrite_links(&mut group.children, lookup),
            SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::Image(_) => {}
        }
    }
}

/// Splits a special body into its command word and arguments (`"ann<<..>>"` → `("ann", "<<..>>")`).
pub(crate) fn split_command(body: &str) -> (&str, &str) {
    let body = body.trim_start();
    let end = body
        .bytes()
        .position(|b| is_space(b) || is_delimiter(b))
        .unwrap_or(body.len());
    let (command, args) = body.split_at(end);
    (command, args.trim())
}

/// Parses whitespace-separated finite numbers, stopping at the first non-number.
pub(crate) fn parse_numbers(text: &str) -> Vec<f64> {
    text.split_ascii_whitespace()
        .map_while(parse_number)
        .collect()
}

pub(crate) fn rgb_floats_to_color(r: f64, g: f64, b: f64) -> Color {
    let to_u8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::rgb8(to_u8(r), to_u8(g), to_u8(b))
}

/// Parses a dvips-style colour: a model with components, or a named colour.
pub(crate) fn parse_color_spec(spec: &str) -> Option<Color> {
    let (model, rest) = split_command(spec);
    let numbers = parse_numbers(rest);
    match (model, numbers.as_slice()) {
        ("RGB", &[r, g, b]) => Some(rgb_floats_to_color(r / 255.0, g / 255.0, b / 255.0)),
        ("rgb" | "gray" | "cmyk", components) => {
            let expected = match model {
                "rgb" => 3,
                "gray" => 1,
                _ => 4,
            };
            (components.len() == expected)
                .then(|| color_from_components(components))
                .flatten()
        }
        (name, []) => named_color(name),
        _ => None,
    }
}

fn named_color(name: &str) -> Option<Color> {
    Some(match name.to_ascii_lowercase().as_str() {
        "black" => Color::BLACK,
        "white" => Color::WHITE,
        "red" => Color::rgb8(255, 0, 0),
        "green" => Color::rgb8(0, 255, 0),
        "blue" => Color::rgb8(0, 0, 255),
        "cyan" => Color::rgb8(0, 255, 255),
        "magenta" => Color::rgb8(255, 0, 255),
        "yellow" => Color::rgb8(255, 255, 0),
        "gray" | "grey" => Color::rgb8(128, 128, 128),
        _ => return None,
    })
}

/// Parses `pdf:bcolor` arguments: `[g]`, `[r g b]`, `[c m y k]`, or a dvips-style colour.
pub(crate) fn parse_pdf_color(spec: &str) -> Option<Color> {
    match spec.trim_start().strip_prefix('[') {
        Some(rest) => {
            let body = rest.split(']').next().unwrap_or(rest);
            color_from_components(&parse_numbers(body))
        }
        None => {
            let numbers = parse_numbers(spec);
            if numbers.is_empty() {
                parse_color_spec(spec)
            } else {
                color_from_components(&numbers)
            }
        }
    }
}

fn color_from_components(components: &[f64]) -> Option<Color> {
    let unit = |v: f64| v.clamp(0.0, 1.0) as f32;
    match *components {
        [level] => Color::gray(unit(level)).ok(),
        [r, g, b] => Some(rgb_floats_to_color(r, g, b)),
        [c, m, y, k] => Color::cmyk(unit(c), unit(m), unit(y), unit(k)).ok(),
        _ => None,
    }
}

/// Parses a TeX dimension into PDF points. A bare number is taken as PDF points.
pub(crate) fn parse_tex_dim_pt(raw: &str) -> Option<f64> {
    const UNITS: [(&str, f64); 9] = [
        ("pt", 72.0 / 72.27),
        ("bp", 1.0),
        ("in", 72.0),
        ("cm", 72.0 / 2.54),
        ("mm", 72.0 / 25.4),
        ("pc", 12.0 * 72.0 / 72.27),
        ("dd", 1238.0 / 1157.0 * 72.0 / 72.27),
        ("cc", 12.0 * 1238.0 / 1157.0 * 72.0 / 72.27),
        ("sp", 72.0 / (72.27 * 65536.0)),
    ];
    let text = raw.trim();
    for (suffix, factor) in UNITS {
        if let Some(number) = text.strip_suffix(suffix) {
            let number = number.strip_suffix("true").unwrap_or(number);
            return parse_number(number.trim()).map(|v| v * factor);
        }
    }
    parse_number(text)
}

/// Returns the dimension following the word `key` in a `key value ...` option list.
pub(crate) fn dim_option(options: &str, key: &str) -> Option<f64> {
    option_tail(options, key)
        .and_then(|tail| tail.split_ascii_whitespace().next())
        .and_then(parse_tex_dim_pt)
}

/// Returns the plain number following the word `key` in a `key value ...` option list.
pub(crate) fn number_option(options: &str, key: &str) -> Option<f64> {
    option_tail(options, key)
        .and_then(|tail| tail.split_ascii_whitespace().next())
        .and_then(parse_number)
}

/// Returns everything after the standalone word `key`.
fn option_tail<'a>(options: &'a str, key: &str) -> Option<&'a str> {
    options.match_indices(key).find_map(|(start, _)| {
        let bytes = options.as_bytes();
        let end = start + key.len();
        let starts_word = start == 0 || bytes.get(start - 1).copied().is_some_and(is_space);
        let ends_word = bytes.get(end).copied().is_none_or(is_space);
        if starts_word && ends_word {
            options.get(end..)
        } else {
            None
        }
    })
}

/// Reads the transform options of `pdf:btrans` / `pdf:image`: `matrix`, or `scale`, `xscale`,
/// `yscale` and `rotate`.
pub(crate) fn parse_transform_options(options: &str) -> Option<[f64; 6]> {
    if let Some(tail) = option_tail(options, "matrix") {
        return parse_numbers(tail).get(..6)?.try_into().ok();
    }
    let scale = number_option(options, "scale");
    let x_scale = number_option(options, "xscale").or(scale);
    let y_scale = number_option(options, "yscale").or(scale);
    let angle = number_option(options, "rotate");
    if x_scale.is_none() && y_scale.is_none() && angle.is_none() {
        return None;
    }
    let (sx, sy) = (x_scale.unwrap_or(1.0), y_scale.unwrap_or(1.0));
    let [cos, sin, neg_sin, cos_y, ..] = rotation(angle.unwrap_or(0.0));
    Some([sx * cos, sx * sin, sy * neg_sin, sy * cos_y, 0.0, 0.0])
}

/// PDF matrix rotating counter-clockwise by `degrees`, exact for quarter turns.
pub(crate) fn rotation(degrees: f64) -> [f64; 6] {
    let (sin, cos) = match degrees.rem_euclid(360.0) {
        0.0 => (0.0, 1.0),
        90.0 => (1.0, 0.0),
        180.0 => (0.0, -1.0),
        270.0 => (-1.0, 0.0),
        _ => degrees.to_radians().sin_cos(),
    };
    [cos, sin, -sin, cos, 0.0, 0.0]
}

/// File name and preceding options of a `pdf:image` special.
///
/// Accepts `... (file.pdf)`, `... "file.pdf"`, `filename(file.pdf)` and `filename file.pdf`.
pub(crate) fn parse_image_args(args: &str) -> Option<(&str, String)> {
    if let Some(start) = args.find(['(', '"']) {
        let (options, tail) = args.split_at(start);
        let name = match tail.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().map(str::to_owned),
            None => read_string(tail),
        }?;
        return Some((options, name)).filter(|(_, name)| !name.is_empty());
    }
    let tail = option_tail(args, "filename")?;
    let name = tail.split_ascii_whitespace().next()?;
    Some((args, name.to_owned()))
}

/// Parses `(name) [@page /XYZ x y ...]` destinations.
///
/// Returns the name, explicit 0-based page (`None` for the current one), and vertical position.
pub(crate) fn parse_dest(args: &str) -> Option<(String, Option<u32>, DestY)> {
    let name = read_string(args)?;
    let (page, y) = parse_view(args.rsplit_once('[').map_or("", |(_, tail)| tail));
    Some((name, page, y))
}

/// Parses the inside of `[@page /XYZ x y ...]`, up to its end.
pub(crate) fn parse_view(array: &str) -> (Option<u32>, DestY) {
    let array = array.split(']').next().unwrap_or(array);
    let page = array.split_ascii_whitespace().find_map(|word| {
        let number = word.strip_prefix("@page")?.parse::<u32>().ok()?;
        number.checked_sub(1)
    });
    if array.contains("@ypos") {
        return (page, DestY::Cursor);
    }
    let y = ["/XYZ", "/FitH", "/FitBH"].iter().find_map(|kind| {
        let tail = option_tail(array, kind)?;
        let index = usize::from(*kind == "/XYZ");
        tail.split_ascii_whitespace()
            .nth(index)
            .and_then(parse_number)
    });
    (page, y.map_or(DestY::Top, DestY::FromBottom))
}

/// Vertical position of a named destination.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum DestY {
    /// Current TeX position (`@ypos`).
    Cursor,
    /// Top of the page.
    Top,
    /// Explicit distance from the bottom of the page.
    FromBottom(f64),
}

/// Extracts the URI or named destination of a link annotation dictionary.
pub(crate) fn parse_link_target(dict: &str) -> Option<LinkTarget> {
    if let Some(uri) = string_value(dict, "URI") {
        return Some(LinkTarget::ExternalUri(uri));
    }
    if name_positions(dict, "GoToR").next().is_some() {
        // Destinations inside other files cannot be resolved against this document.
        return None;
    }
    string_value(dict, "D")
        .or_else(|| string_value(dict, "Dest"))
        .map(LinkTarget::NamedDest)
}

/// Reads an array of numbers.
pub(crate) fn parse_components(value: &str) -> Option<Vec<f64>> {
    let inner = value.trim().strip_prefix('[')?.split([']', '[']).next()?;
    Some(parse_numbers(inner))
}

/// Splits a number from what follows it, with or without a space.
pub(crate) fn split_number(text: &str) -> Option<(f64, &str)> {
    let (number, rest) = split_command(text);
    Some((parse_number(number)?, rest))
}

/// Reads the frame of a link annotation from its `/Border`, `/BS` and `/C`, as `hyperref` sets
/// them. A link without a colour, or with a width of zero, has none.
pub(crate) fn parse_link_border(dict: &str) -> Option<LinkBorder> {
    let entries = parse_entries(dict)?;
    let color = color_from_components(&parse_components(find_entry(&entries, "C")?)?)?;
    let style = find_entry(&entries, "BS").and_then(parse_entries);
    let (width, dash, underline) = match &style {
        // `/BS` takes precedence over `/Border`.
        Some(style) => {
            let name = find_entry(style, "S");
            let dash = (name == Some("/D"))
                .then(|| find_entry(style, "D").and_then(parse_components))
                .map(|dash| dash.unwrap_or_else(|| vec![3.0]));
            let width = find_entry(style, "W").and_then(parse_number);
            (width.unwrap_or(1.0), dash, name == Some("/U"))
        }
        None => match find_entry(&entries, "Border") {
            Some(border) => {
                let border = border.trim().strip_prefix('[')?;
                let (lengths, dash) = border.split_once('[').map_or((border, None), |(a, b)| {
                    (a, Some(parse_numbers(b.split(']').next().unwrap_or(b))))
                });
                let lengths = parse_numbers(lengths.split(']').next().unwrap_or(lengths));
                (*lengths.get(2)?, dash, false)
            }
            None => (1.0, None, false),
        },
    };
    let dash: Vec<f32> = dash.unwrap_or_default().iter().map(|&v| v as f32).collect();
    let border = LinkBorder {
        width_pt: width as f32,
        color,
        dash,
        underline,
    };
    border.validate().is_ok().then_some(border)
}

/// Returns the name, without its slash, that directly follows the name `/key`.
pub(crate) fn name_value<'a>(dict: &'a str, key: &str) -> Option<&'a str> {
    name_positions(dict, key).find_map(|end| {
        let value = dict.get(end..)?.trim_start().strip_prefix('/')?;
        let length = value
            .bytes()
            .position(|b| is_space(b) || is_delimiter(b))
            .unwrap_or(value.len());
        value.get(..length)
    })
}

/// Returns the string that directly follows the name `/key`.
pub(crate) fn string_value(dict: &str, key: &str) -> Option<String> {
    name_positions(dict, key).find_map(|end| read_string(dict.get(end..)?))
}

/// Yields the end offset of each `/key` name outside string literals.
fn name_positions<'a>(dict: &'a str, key: &'a str) -> impl Iterator<Item = usize> + 'a {
    let bytes = dict.as_bytes();
    let mut pos = 0;
    let mut depth = 0usize;
    std::iter::from_fn(move || {
        while let Some(&byte) = bytes.get(pos) {
            pos += 1;
            match byte {
                b'\\' if depth > 0 => pos += 1,
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'/' if depth == 0 => {
                    let start = pos;
                    while bytes
                        .get(pos)
                        .is_some_and(|&b| !is_space(b) && !is_delimiter(b))
                    {
                        pos += 1;
                    }
                    if bytes.get(start..pos) == Some(key.as_bytes()) {
                        return Some(pos);
                    }
                }
                _ => {}
            }
        }
        None
    })
}

/// Longest text, in characters, that is taken from a dictionary.
const MAX_TEXT_CHARS: usize = 8000;

/// Decodes a text string: UTF-16 or UTF-8 with a byte order mark, or PDFDocEncoding.
pub(crate) fn text_string(bytes: &[u8]) -> String {
    if let Some(utf16) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16(utf16, u16::from_be_bytes)
    } else if let Some(utf16) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16(utf16, u16::from_le_bytes)
    } else if let Some(utf8) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        String::from_utf8_lossy(utf8).into_owned()
    } else {
        match std::str::from_utf8(bytes) {
            Ok(text) if !text.is_ascii() => text.to_owned(),
            _ => bytes.iter().copied().map(pdf_doc_char).collect(),
        }
    }
}

/// Returns the text string of `key`, trimmed and without control characters.
///
/// Texts are UTF-16 or UTF-8 with a byte order mark, or in PDFDocEncoding. XeTeX writes characters
/// that the document did not escape as UTF-8 without a mark, which is recognized too.
pub(crate) fn text_value(entries: &Entries, key: &str) -> Option<String> {
    let bytes = read_string_bytes(find_entry(entries, key)?)?;
    let text = text_string(&bytes);
    let text = text.chars().map(|c| if c == '\n' { ' ' } else { c });
    let text: String = text
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect();
    Some(text.trim().to_owned())
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units: Vec<u16> = bytes.as_chunks().0.iter().map(|&pair| unit(pair)).collect();
    String::from_utf16_lossy(&units)
}

/// Character of a byte in PDFDocEncoding.
fn pdf_doc_char(byte: u8) -> char {
    const FROM_0X18: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
    const FROM_0X80: [char; 33] = [
        '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚',
        '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{FFFD}', '€',
    ];
    match byte {
        0x18..=0x1F => FROM_0X18[usize::from(byte - 0x18)],
        0x80..=0xA0 => FROM_0X80[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

/// Reads the literal `(...)` or hexadecimal `<...>` PDF string at the start of `text`.
fn read_string(text: &str) -> Option<String> {
    let bytes = read_string_bytes(text)?;
    Some(match bytes.strip_prefix(&[0xFE, 0xFF]) {
        Some(utf16) => decode_utf16(utf16, u16::from_be_bytes),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn read_string_bytes(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_start();
    if let Some(body) = text.strip_prefix('(') {
        return read_literal_string(body.as_bytes());
    }
    let body = text.strip_prefix('<').filter(|b| !b.starts_with('<'))?;
    read_hex_string(body.as_bytes())
}

pub(crate) fn read_literal_string(body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut depth = 1usize;
    let mut iter = body.iter().copied().peekable();
    while let Some(byte) = iter.next() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(out);
                }
            }
            b'\\' => {
                match iter.next()? {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'\n' => {}
                    digit @ b'0'..=b'7' => {
                        let mut value = u32::from(digit - b'0');
                        for _ in 0..2 {
                            let Some(next) = iter.next_if(|b| matches!(b, b'0'..=b'7')) else {
                                break;
                            };
                            value = value * 8 + u32::from(next - b'0');
                        }
                        out.push((value & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
                continue;
            }
            _ => {}
        }
        out.push(byte);
    }
    None
}

pub(crate) fn read_hex_string(body: &[u8]) -> Option<Vec<u8>> {
    let end = body.iter().position(|&b| b == b'>')?;
    let mut digits: Vec<u8> = body[..end]
        .iter()
        .filter_map(|&b| char::from(b).to_digit(16))
        .map(|d| d as u8)
        .collect();
    if digits.len() % 2 == 1 {
        digits.push(0);
    }
    Some(
        digits
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[hi, lo]| (hi << 4) | lo)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_cover_all_models_and_names() {
        assert_eq!(
            parse_color_spec("rgb 1 0 0.5"),
            Some(Color::rgb8(255, 0, 128))
        );
        assert_eq!(
            parse_color_spec("RGB 255 128 0"),
            Some(Color::rgb8(255, 128, 0))
        );
        assert_eq!(parse_color_spec("gray 0.25"), Some(Color::Gray(0.25)));
        assert_eq!(
            parse_color_spec("cmyk 1 0 0 0.5"),
            Color::cmyk(1.0, 0.0, 0.0, 0.5).ok()
        );
        assert_eq!(parse_color_spec("magenta"), Some(Color::rgb8(255, 0, 255)));
        assert_eq!(parse_color_spec("rgb 1 0"), None);
        assert_eq!(parse_color_spec("nosuchcolor"), None);
        assert_eq!(parse_pdf_color("[0 0 1]"), Some(Color::rgb8(0, 0, 255)));
        assert_eq!(parse_pdf_color("[1] [0]"), Some(Color::Gray(1.0)));
    }

    #[test]
    fn link_targets_handle_escapes_hex_and_decoy_keys() {
        assert_eq!(
            parse_link_target(r"<</A<</S/URI/URI(https://e.org/a_\(b\)?/D(x))>>>>"),
            Some(LinkTarget::ExternalUri(
                "https://e.org/a_(b)?/D(x)".to_owned()
            ))
        );
        assert_eq!(
            parse_link_target("<</DA(no)/A<</S/GoTo/D(section.1)>>>>"),
            Some(LinkTarget::NamedDest("section.1".to_owned()))
        );
        assert_eq!(
            parse_link_target("<</A<</S/GoTo/D<FEFF00E9>>>>>"),
            Some(LinkTarget::NamedDest("é".to_owned()))
        );
        assert_eq!(
            parse_link_target("<</A<</S/GoToR/F(other.pdf)/D(x)>>>>"),
            None
        );
        assert_eq!(parse_link_target("<</A<</S/URI/URI(unterminated"), None);
    }

    #[test]
    fn dest_and_image_arguments() {
        assert_eq!(
            parse_dest("(section.1) [@thispage /XYZ @xpos @ypos null]"),
            Some(("section.1".to_owned(), None, DestY::Cursor))
        );
        assert_eq!(
            parse_dest("(p) [@page3 /XYZ 72 700 null]"),
            Some(("p".to_owned(), Some(2), DestY::FromBottom(700.0)))
        );
        assert_eq!(
            parse_dest("(p) [@thispage /Fit]"),
            Some(("p".to_owned(), None, DestY::Top))
        );
        let (options, name) =
            parse_image_args("matrix 1.0 0.0 0.0 1.0 0.0 0.0 page 0 (./fig.pdf)").unwrap();
        assert_eq!(name, "./fig.pdf");
        assert_eq!(
            parse_transform_options(options),
            Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
        );
        assert_eq!(
            parse_image_args("width 10bp filename plot.pdf").map(|(_, n)| n),
            Some("plot.pdf".to_owned())
        );
        assert_eq!(rotation(90.0), [0.0, 1.0, -1.0, 0.0, 0.0, 0.0]);
    }
}
