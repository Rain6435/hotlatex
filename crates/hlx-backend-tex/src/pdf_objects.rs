//! PDF objects that documents define with specials such as `pdf:obj`, `pdf:put` and `pdf:bxobj`.
//!
//! The scene has no counterpart for gradients, tiling patterns and soft masks. What is painted with
//! them becomes a small PDF file, which is placed like an included PDF figure.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use hlx_scene::{
    ContentHash, ImageDescriptor, ImageFormat, ImageId, ResourceRegistry, SceneItem, Size,
};

use crate::asset_resolver::TexAssetResolver;
use crate::pdf_literal::{is_delimiter, is_space};

/// Entries of a PDF dictionary: names without their slash, and the source of their values.
pub(crate) type Entries = Vec<(String, String)>;

/// Bytes that the objects of one picture may take, against definitions that refer to each other
/// over and over.
const MAX_PICTURE_BYTES: usize = 64 << 20;

/// Box of a form in its own coordinates, with Y up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FormBox {
    pub(crate) left: f64,
    pub(crate) bottom: f64,
    pub(crate) right: f64,
    pub(crate) top: f64,
}

/// Form that was defined between `pdf:bxobj` and `pdf:exobj`.
#[derive(Debug, Clone)]
pub(crate) struct Form {
    pub(crate) bounds: FormBox,
    /// Content stream, without the text and rules that TeX typeset.
    pub(crate) content: String,
    pub(crate) resources: Entries,
    /// Further entries of the form's dictionary.
    pub(crate) attributes: Entries,
    /// The same content as scene items, relative to the form's origin.
    pub(crate) items: Vec<SceneItem>,
    /// Whether `items` lacks a gradient of `content`.
    pub(crate) has_shading: bool,
}

#[derive(Debug, Clone)]
enum Object {
    Entries(Entries),
    Value(String),
    Stream { data: Arc<[u8]>, dictionary: String },
    Form(Arc<Form>),
}

/// Named objects of a document.
#[derive(Debug, Clone, Default)]
pub(crate) struct PdfObjects {
    objects: BTreeMap<String, Object>,
}

impl PdfObjects {
    /// `pdf:obj @name value`, where the value may be a stream: `<<...>> stream ... endstream`.
    pub(crate) fn define(&mut self, args: &str) {
        if let Some((name, value)) = split_reference(args) {
            let object = if let Some(stream) = inline_stream(value) {
                stream
            } else {
                match parse_entries(value) {
                    Some(entries) => Object::Entries(entries),
                    None => Object::Value(value.to_owned()),
                }
            };
            self.objects.insert(name.to_owned(), object);
        }
    }

    /// `pdf:put @name <<...>>`; returns the entries if the object is a predefined one, such as
    /// `@resources`.
    pub(crate) fn put(&mut self, args: &str) -> Option<(String, Entries)> {
        let (name, value) = split_reference(args)?;
        let new = parse_entries(value)?;
        if let Some(Object::Entries(entries)) = self.objects.get_mut(name) {
            merge_entries(entries, new);
            return None;
        }
        Some((name.to_owned(), new))
    }

    /// `pdf:stream @name (data) <<...>>`
    pub(crate) fn define_stream(&mut self, args: &str) {
        let Some((name, rest)) = split_reference(args) else {
            return;
        };
        let Some((data, dictionary)) = split_string(rest) else {
            return;
        };
        let dictionary = parse_entries(dictionary).unwrap_or_default();
        self.objects.insert(
            name.to_owned(),
            Object::Stream {
                data: data.into_bytes().into(),
                dictionary: write_entries(&dictionary),
            },
        );
    }

    /// Defines `name` with a dictionary and, for streams, the data as it is in the file.
    pub(crate) fn define_object(
        &mut self,
        name: String,
        dictionary: &str,
        data: Option<Arc<[u8]>>,
    ) {
        let object = match (data, parse_entries(dictionary)) {
            (Some(data), entries) => {
                let mut dictionary = entries.unwrap_or_default();
                // `stream` writes the length.
                dictionary.retain(|(key, _)| key != "Length");
                Object::Stream {
                    data,
                    dictionary: write_entries(&dictionary),
                }
            }
            (None, Some(entries)) => Object::Entries(entries),
            (None, None) => Object::Value(dictionary.to_owned()),
        };
        self.objects.insert(name, object);
    }

    /// Text of the object `name`, if it is no dictionary or stream.
    pub(crate) fn value(&self, name: &str) -> Option<String> {
        match self.objects.get(name)? {
            Object::Value(value) => Some(value.clone()),
            _ => None,
        }
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.objects.remove(name);
    }

    /// Dictionary and data of the stream `name`.
    pub(crate) fn stream(&self, name: &str) -> Option<(Entries, Arc<[u8]>)> {
        match self.objects.get(name)? {
            Object::Stream { data, dictionary } => Some((
                parse_entries(&format!("<<{dictionary}>>"))?,
                Arc::clone(data),
            )),
            _ => None,
        }
    }

    pub(crate) fn define_form(&mut self, name: String, form: Form) {
        self.objects.insert(name, Object::Form(Arc::new(form)));
    }

    pub(crate) fn form(&self, name: &str) -> Option<Arc<Form>> {
        match self.objects.get(name)? {
            Object::Form(form) => Some(Arc::clone(form)),
            _ => None,
        }
    }

    /// Looks up `/category /name` in `resources`, such as an `ExtGState`.
    pub(crate) fn resource(
        &self,
        resources: &Entries,
        category: &str,
        name: &str,
    ) -> Option<String> {
        let table = self.entries(find_entry(resources, category)?)?;
        find_entry(&table, name).map(str::to_owned)
    }

    /// Reads a dictionary, given in place or by reference.
    pub(crate) fn entries(&self, value: &str) -> Option<Entries> {
        match split_reference(value) {
            Some((name, _)) => match self.objects.get(name)? {
                Object::Entries(entries) => Some(entries.clone()),
                Object::Value(value) => parse_entries(value),
                Object::Stream { .. } | Object::Form(_) => None,
            },
            None => parse_entries(value),
        }
    }

    /// Whether `source` leads to a form with text whose fonts are not among the objects.
    /// `has_text` tells whether a content stream has text.
    pub(crate) fn misses_fonts(&self, source: &str, has_text: fn(&[u8]) -> bool) -> bool {
        let mut waiting = vec![source.to_owned()];
        let mut seen = BTreeSet::new();
        while let Some(source) = waiting.pop() {
            let mut rest = source.as_str();
            while let Some((_, name, tail)) = next_reference(rest) {
                rest = tail;
                if !seen.insert(name.to_owned()) {
                    continue;
                }
                match self.objects.get(name) {
                    Some(Object::Entries(entries)) => waiting.push(write_entries(entries)),
                    Some(Object::Value(value)) => waiting.push(value.clone()),
                    Some(Object::Stream { data, dictionary }) => {
                        let entries = parse_entries(&format!("<<{dictionary}>>"));
                        let entries = entries.unwrap_or_default();
                        let is_plain = find_entry(&entries, "Filter").is_none()
                            && find_entry(&entries, "Subtype") == Some("/Form");
                        if is_plain && has_text(data) && !self.has_fonts(&entries) {
                            return true;
                        }
                        waiting.push(dictionary.clone());
                    }
                    Some(Object::Form(_)) | None => {}
                }
            }
        }
        false
    }

    /// Whether all fonts of a form with the dictionary `form` are known.
    fn has_fonts(&self, form: &Entries) -> bool {
        let fonts = find_entry(form, "Resources")
            .and_then(|resources| self.entries(resources))
            .and_then(|resources| self.entries(find_entry(&resources, "Font")?));
        fonts.is_some_and(|fonts| {
            fonts.iter().all(|(_, font)| {
                split_reference(font).is_none_or(|(name, _)| self.objects.contains_key(name))
            })
        })
    }

    /// Writes a one-page PDF file that shows `content`, with the transparency `group` if it is one.
    pub(crate) fn picture(
        &self,
        content: &str,
        resources: &Entries,
        bounds: FormBox,
        group: Option<&str>,
    ) -> Option<(Vec<u8>, Size)> {
        let size = Size {
            width: bounds.right - bounds.left,
            height: bounds.top - bounds.bottom,
        };
        if !(size.width > 0.0 && size.height > 0.0) {
            return None;
        }
        let mut writer = PictureWriter {
            objects: self,
            numbers: BTreeMap::new(),
            queue: Vec::new(),
        };
        let page_resources = writer.link(&write_entries(resources));
        let group = group.map_or_else(String::new, |group| {
            format!("/Group {}", writer.link(group))
        });
        let content = format!(
            "1 0 0 1 {} {} cm\n{content}",
            number(-bounds.left),
            number(-bounds.bottom)
        );
        let mut bodies = vec![
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
            format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {} {}]/Contents 4 0 R/Resources<<{page_resources}>>{group}>>",
                number(size.width),
                number(size.height)
            )
            .into_bytes(),
            stream("", content.as_bytes()),
        ];
        let mut length = bodies.iter().map(Vec::len).sum::<usize>();
        let mut next = 0;
        while let Some(name) = writer.queue.get(next).cloned() {
            let body = writer.body(&name);
            length += body.len();
            if length > MAX_PICTURE_BYTES {
                return None;
            }
            bodies.push(body);
            next += 1;
        }
        Some((write_file(&bodies), size))
    }
}

/// Gives numbers to the objects that a picture uses. The first four belong to the page.
struct PictureWriter<'a> {
    objects: &'a PdfObjects,
    numbers: BTreeMap<String, usize>,
    queue: Vec<String>,
}

impl PictureWriter<'_> {
    /// Replaces `@name` in `source` by references. Unknown objects become `null`.
    fn link(&mut self, source: &str) -> String {
        let mut linked = String::with_capacity(source.len());
        let mut rest = source;
        while let Some((before, name, tail)) = next_reference(rest) {
            linked.push_str(before);
            if self.objects.objects.contains_key(name) {
                let queue = &mut self.queue;
                let number = *self.numbers.entry(name.to_owned()).or_insert_with(|| {
                    queue.push(name.to_owned());
                    queue.len() + 4
                });
                linked.push_str(&format!("{number} 0 R"));
            } else {
                linked.push_str("null");
            }
            rest = tail;
        }
        linked.push_str(rest);
        linked
    }

    fn body(&mut self, name: &str) -> Vec<u8> {
        let objects = self.objects;
        match objects.objects.get(name) {
            Some(Object::Entries(entries)) => {
                format!("<<{}>>", self.link(&write_entries(entries))).into_bytes()
            }
            Some(Object::Value(value)) => self.link(value).into_bytes(),
            Some(Object::Stream { data, dictionary }) => stream(&self.link(dictionary), data),
            Some(Object::Form(form)) => {
                let FormBox {
                    left,
                    bottom,
                    right,
                    top,
                } = form.bounds;
                let dictionary = format!(
                    "/Type/XObject/Subtype/Form/BBox[{} {} {} {}]/Resources<<{}>>{}",
                    number(left),
                    number(bottom),
                    number(right),
                    number(top),
                    self.link(&write_entries(&form.resources)),
                    self.link(&write_entries(&form.attributes))
                );
                stream(&dictionary, form.content.as_bytes())
            }
            None => b"null".to_vec(),
        }
    }
}

/// Splits `source` at its first `@name` outside of strings: the text before it, the name, and the rest.
fn next_reference(source: &str) -> Option<(&str, &str, &str)> {
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'(' {
            at += string_length(&bytes[at..]).max(1);
            continue;
        }
        let is_start = at == 0
            || is_space(bytes[at - 1])
            || is_delimiter(bytes[at - 1]) && bytes[at - 1] != b'/';
        if byte == b'@'
            && is_start
            && let Some((name, tail)) = split_reference(&source[at..])
        {
            return Some((&source[..at], name, tail));
        }
        at += 1;
    }
    None
}

/// Destination of the pictures that are made while a page is read.
pub(crate) struct Pictures<'a> {
    pub(crate) resources: &'a mut ResourceRegistry,
    pub(crate) resolver: Option<&'a mut TexAssetResolver>,
}

impl Pictures<'_> {
    pub(crate) fn add(&mut self, (bytes, size): (Vec<u8>, Size)) -> Option<ImageId> {
        let resolver = self.resolver.as_deref_mut()?;
        let content_hash: ContentHash = resolver.add_picture(bytes);
        self.resources
            .register_image(ImageDescriptor {
                format: ImageFormat::PdfXObject,
                intrinsic_size: size,
                content_hash,
            })
            .ok()
    }
}

/// Formats a coordinate, without the exponents that PDF does not know.
pub(crate) fn number(value: f64) -> String {
    let text = format!("{value:.5}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0" } else { text }.to_owned()
}

pub(crate) fn merge_entries(entries: &mut Entries, new: Entries) {
    for (key, value) in new {
        match entries.iter_mut().find(|(known, _)| *known == key) {
            Some(entry) => entry.1 = value,
            None => entries.push((key, value)),
        }
    }
}

pub(crate) fn find_entry<'a>(entries: &'a Entries, key: &str) -> Option<&'a str> {
    entries
        .iter()
        .find(|(known, _)| known == key)
        .map(|(_, value)| value.as_str())
}

/// Splits `@name rest`.
pub(crate) fn split_reference(source: &str) -> Option<(&str, &str)> {
    let rest = source.trim_start().strip_prefix('@')?;
    let end = rest
        .bytes()
        .position(|b| is_space(b) || is_delimiter(b))
        .unwrap_or(rest.len());
    let (name, rest) = rest.split_at(end);
    Some((name, rest.trim()))
}

/// Parses `<</Key value ...>>` without looking into the values.
pub(crate) fn parse_entries(source: &str) -> Option<Entries> {
    let source = source.trim();
    let body = &source[..value_end(source)];
    let body = body.strip_prefix("<<")?.strip_suffix(">>")?;
    let mut entries = Vec::new();
    let mut rest = body.trim_start();
    while let Some(tail) = rest.strip_prefix('/') {
        let end = tail
            .bytes()
            .position(|b| is_space(b) || is_delimiter(b))
            .unwrap_or(tail.len());
        let (key, tail) = tail.split_at(end);
        // Numbers of an indirect reference and similar values run up to the next name.
        let tail = tail.trim_start();
        let mut end = value_end(tail);
        while tail[end..]
            .trim_start()
            .starts_with(|c: char| c != '/' && c != '>')
        {
            let gap = tail[end..].len() - tail[end..].trim_start().len();
            end += gap + value_end(&tail[end + gap..]).max(1);
            if !tail.is_char_boundary(end) || end >= tail.len() {
                end = tail.len();
                break;
            }
        }
        entries.push((key.to_owned(), tail[..end].trim_end().to_owned()));
        rest = tail[end..].trim_start();
    }
    Some(entries)
}

pub(crate) fn write_entries(entries: &Entries) -> String {
    entries
        .iter()
        .map(|(key, value)| format!("/{key} {value} "))
        .collect()
}

/// Reads the pairs in the array of a number tree: `[0 <<..>> 4 @name]`. A number without a value
/// has an empty one, and a number that is too large ends the array.
pub(crate) fn numbered_values(array: &str) -> impl Iterator<Item = (u32, &str)> {
    let array = array.trim();
    let array = array.strip_prefix('[').unwrap_or_default();
    let mut rest = array.strip_suffix(']').unwrap_or_default();
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number = rest[..digits].parse().ok()?;
        rest = rest[digits..].trim_start();
        let (value, tail) = rest.split_at(value_end(rest));
        rest = tail;
        Some((number, value))
    })
}

/// Returns the length of the PDF value at the start of `source`.
fn value_end(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut pos = 0;
    while let Some(&byte) = bytes.get(pos) {
        match byte {
            b'(' => {
                pos += string_length(&bytes[pos..]);
                if depth == 0 {
                    return pos;
                }
                continue;
            }
            b'<' | b'[' => depth += 1,
            b'>' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return pos + 1;
                }
            }
            _ if depth > 0 => {}
            b'/' if pos == 0 => {}
            _ if is_space(byte) || is_delimiter(byte) => return pos,
            _ => {}
        }
        pos += 1;
    }
    bytes.len()
}

/// Length of the literal string at the start of `bytes`, with its parentheses.
pub(crate) fn string_length(bytes: &[u8]) -> usize {
    let mut depth = 0usize;
    let mut pos = 0;
    while let Some(&byte) = bytes.get(pos) {
        pos += 1;
        match byte {
            b'\\' => pos += 1,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    pos.min(bytes.len())
}

/// Reads a stream object that is written out in one special, as `pgfplots` does for the data of
/// its smooth surfaces. The data is filtered into text there, so it arrives unchanged.
fn inline_stream(value: &str) -> Option<Object> {
    let value = value.trim_start();
    if !value.starts_with("<<") {
        return None;
    }
    let (dictionary, rest) = value.split_at(value_end(value));
    let rest = rest.trim_start().strip_prefix("stream")?;
    let rest = rest.strip_prefix('\r').unwrap_or(rest);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let data = &rest[..rest.rfind("endstream")?];
    let data = data.strip_suffix('\n').unwrap_or(data);
    let data = data.strip_suffix('\r').unwrap_or(data);
    let mut dictionary = parse_entries(dictionary)?;
    // `stream` writes the length of the data as it is here.
    dictionary.retain(|(key, _)| key != "Length");
    Some(Object::Stream {
        data: data.as_bytes().into(),
        dictionary: write_entries(&dictionary),
    })
}

/// Splits `(string) rest` and undoes the escapes of the string.
fn split_string(source: &str) -> Option<(String, &str)> {
    let source = source.trim_start();
    if !source.starts_with('(') {
        return None;
    }
    let length = string_length(source.as_bytes());
    let inner = source.get(1..length.checked_sub(1)?)?;
    let mut text = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => text.push('\n'),
                Some('r') => text.push('\r'),
                Some('t') => text.push('\t'),
                Some(other) => text.push(other),
                None => {}
            },
            _ => text.push(c),
        }
    }
    Some((text, source.get(length..)?.trim()))
}

fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("<<{dictionary}/Length {}>>stream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

fn write_file(bodies: &[Vec<u8>]) -> Vec<u8> {
    let mut file = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::with_capacity(bodies.len());
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(file.len());
        file.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        file.extend_from_slice(body);
        file.extend_from_slice(b"\nendobj\n");
    }
    let table = file.len();
    let count = bodies.len() + 1;
    let mut end = format!("xref\n0 {count}\n0000000000 65535 f \n");
    for offset in offsets {
        end.push_str(&format!("{offset:010} 00000 n \n"));
    }
    end.push_str(&format!(
        "trailer\n<</Size {count}/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n"
    ));
    file.extend_from_slice(end.as_bytes());
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(source: &str) -> Entries {
        parse_entries(source).unwrap()
    }

    #[test]
    fn references_are_not_looked_for_in_strings() {
        assert_eq!(
            next_reference("[/I (@a) @b 1]"),
            Some(("[/I (@a) ", "b", "1]"))
        );
        assert_eq!(next_reference("(\\)@a) x@a /@a"), None);
    }

    #[test]
    fn dictionaries_split_into_keys_and_values() {
        let parsed = entries("<< /A 5 0 R/B<</C (x>>\\)) /D [1 <<>>]>> /E /F /G @h /I -.5>> tail");
        let expected = [
            ("A", "5 0 R"),
            ("B", "<</C (x>>\\)) /D [1 <<>>]>>"),
            ("E", "/F"),
            ("G", "@h"),
            ("I", "-.5"),
        ];
        assert_eq!(
            parsed,
            expected.map(|(key, value)| (key.to_owned(), value.to_owned()))
        );
        assert_eq!(parse_entries("[1 2]"), None);
        for malformed in [
            "<<",
            "<</",
            "<</A",
            "<</A>>",
            "<</A(>>",
            "<<é/é é>>",
            ">>",
            "",
        ] {
            let _ = parse_entries(malformed);
        }
    }

    #[test]
    fn objects_may_be_streams() {
        let mut objects = PdfObjects::default();
        objects.define("@data << /Kind /Test /Length 99 >> \n  stream\n00ff>\nendstream\n   ");
        let bounds = FormBox {
            left: 0.0,
            bottom: 0.0,
            right: 1.0,
            top: 1.0,
        };
        let resources = entries("<</X @data>>");
        let (bytes, _) = objects.picture("", &resources, bounds, None).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("<</Kind /Test /Length 5>>stream\n00ff>\nendstream"));
        for malformed in ["<<>> stream", "<< stream endstream", "<<>> streamendstream"] {
            objects.define(&format!("@bad {malformed}"));
        }
    }

    #[test]
    fn pictures_contain_the_objects_that_they_use() {
        let mut objects = PdfObjects::default();
        objects.define("@used <</Parent @loop>>");
        objects.define("@loop <<>>");
        assert_eq!(objects.put("@loop <</Back @used /Gone @missing>>"), None);
        objects.define("@unused <</Never 1>>");
        objects.define_stream("@data (a\\(b) <</Kind /Test>>");
        let resources = entries("<</X @used /Y @data /Mail /a@b>>");
        let bounds = FormBox {
            left: -1.0,
            bottom: -2.0,
            right: 9.0,
            top: 3.0,
        };
        let (bytes, size) = objects.picture("0 g", &resources, bounds, None).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!((size.width, size.height), (10.0, 5.0));
        assert!(text.contains("1 0 0 1 1 2 cm\n0 g"));
        assert!(text.contains("/X 5 0 R/Y 6 0 R/Mail /a@b"));
        assert!(text.contains("<</Parent 7 0 R>>"));
        assert!(text.contains("/Back 5 0 R/Gone null"));
        assert!(text.contains("<</Kind /Test /Length 3>>stream\na(b\nendstream"));
        assert!(!text.contains("Never"));
    }
}
