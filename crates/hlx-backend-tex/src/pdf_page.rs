//! Reads the pages that pdfTeX or LuaTeX has finished from the PDF file that it is still writing.
//!
//! At the end of `\shipout`, the file has the page with its content, forms, images and links. What
//! they only write at the end of the document comes in a [`PageInfo`]: fonts, the names of link
//! targets, and the resources that `pgf` shares between all pages.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use hlx_scene::{
    Compositing, FillRule, GlyphRun, GroupItem, ImageItem, PageScene, Point, PositionedGlyph, Rect,
    ResourceRegistry, SceneItem, SceneKind, Size, Transform2D,
};
use hlx_vfs::Vfs;

use crate::asset_resolver::TexAssetResolver;
use crate::document::{DocumentRecord, has_unknown_action};
use crate::error::TexBridgeError;
use crate::fonts::{EncodedGlyph, MapEntry, OutlineFont, TexFont, TexFontShape};
use crate::graphics::{PageGraphics, XdvWarning, color_operator};
use crate::pdf_literal::{Operand, is_delimiter, is_space, parse_number};
use crate::pdf_objects::{
    Entries, FormBox, Pictures, find_entry, merge_entries, number, parse_entries, split_reference,
    string_length, write_entries,
};
use crate::specials::{
    DestinationTable, parse_link_border, parse_link_target, parse_numbers, read_hex_string,
    read_literal_string, string_value, text_string,
};
use crate::unsupported;
use crate::xdv::glyph_extent;

/// Forms inside forms that are followed.
const MAX_FORM_DEPTH: usize = 16;

/// Bytes of forms and images that one page may use, where each use of the same one counts again.
const MAX_OBJECT_BYTES: usize = 256 << 20;

/// What the use of an object costs at least, in the same unit.
const OBJECT_COST: usize = 4096;

/// Gap between two characters, in em, that begins another run. Kerns are smaller, spaces larger.
const WORD_GAP: f64 = 0.14;

/// Identity matrix in PDF operand order.
const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Clockwise 90° rotation in PDF user space (y up) so vertical writing mode (WMode 1,
/// e.g. `luatexja` `\tate`) advances glyphs downward along `-y` with each glyph turned.
const VERTICAL_MATRIX: [f64; 6] = [0.0, -1.0, 1.0, 0.0, 0.0, 0.0];

/// What the engine says about a page that is not in the PDF file yet.
#[derive(Debug, Default)]
struct PageInfo {
    page: Option<u32>,
    fonts: BTreeMap<u32, FontSource>,
    /// Characters of LuaTeX's fonts, with the number of the font and the code.
    glyphs: Vec<(u32, u32, GlyphInfo)>,
    /// Names of link targets by the number of their object.
    destinations: Vec<(u32, String)>,
    /// Dictionaries by the number of the object in which they will be.
    objects: Vec<(u32, String)>,
}

#[derive(Debug, Clone, PartialEq)]
enum FontSource {
    /// Font with 8-bit codes, as in `pdftex.map`.
    Mapped { name: String, entry: MapEntry },
    /// Font whose 16-bit codes are glyphs.
    Wide {
        path: String,
        /// Face in a font collection.
        index: u32,
        /// Units per em, if the size in the file is meant for outlines with 1000 of them.
        units: f64,
        is_vertical: bool,
    },
    /// Font whose glyphs a program in Lua draws.
    Lua { name: String },
}

/// Character of a font as LuaTeX knows it.
#[derive(Debug, Clone, PartialEq)]
struct GlyphInfo {
    /// Width in em, as in the `/Widths` of the font.
    width: f64,
    text: String,
}

/// Font that the pages use.
#[derive(Debug, Clone)]
struct PageFont {
    source: FontSource,
    shape: Option<PageFontShape>,
    glyphs: BTreeMap<u32, GlyphInfo>,
}

#[derive(Debug, Clone)]
enum PageFontShape {
    Tex(Arc<TexFont>),
    Wide(Arc<OutlineFont>),
}

impl PageInfo {
    /// Reads the lines of `hlx_page_info`, see `tools/pdftex-wasm/src/pages.c`.
    fn parse(text: &str) -> Self {
        let mut info = Self::default();
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let number = |index: usize| fields.get(index)?.trim().parse::<u32>().ok();
            match *fields.as_slice() {
                ["P", _] => info.page = number(1),
                ["F", _, name, file, encoding, slant, extend] => {
                    let thousandth = |text: &str| text.parse::<f32>().unwrap_or(0.0) / 1000.0;
                    let font = FontSource::Mapped {
                        name: name.to_owned(),
                        entry: MapEntry {
                            font_file: file.to_owned(),
                            encoding_file: (!encoding.is_empty()).then(|| encoding.to_owned()),
                            slant: thousandth(slant),
                            extend: thousandth(extend),
                        },
                    };
                    info.fonts.extend(number(1).map(|number| (number, font)));
                }
                ["W", _, path, _, _, vertical] => {
                    let font = FontSource::Wide {
                        path: path.to_owned(),
                        index: number(3).unwrap_or(0),
                        units: number(4).map_or(1000.0, f64::from).clamp(16.0, 16384.0),
                        is_vertical: vertical == "1",
                    };
                    info.fonts.extend(number(1).map(|number| (number, font)));
                }
                ["U", _, name] => {
                    let name = name.to_owned();
                    let font = number(1).map(|number| (number, FontSource::Lua { name }));
                    info.fonts.extend(font);
                }
                ["G", _, _, width, text] => {
                    let glyph = GlyphInfo {
                        width: width.parse::<i32>().map_or(0.0, f64::from) / 1e4,
                        text: utf16_text(text),
                    };
                    let codes = number(1).zip(number(2));
                    info.glyphs
                        .extend(codes.map(|(font, code)| (font, code, glyph)));
                }
                ["D", _, name] => info
                    .destinations
                    .extend(number(1).map(|number| (number, name.to_owned()))),
                ["O", _, dictionary] => info
                    .objects
                    .extend(number(1).map(|number| (number, dictionary.to_owned()))),
                _ => {}
            }
        }
        info
    }
}

/// Text state of a content stream.
#[derive(Debug, Clone)]
struct Text {
    font: Option<Arc<PageFont>>,
    size: f64,
    /// Matrix at the start of the line.
    line: [f64; 6],
    /// Distance from there, before the matrix.
    pen: f64,
    /// Whether the text only moves the pen.
    is_hidden: bool,
    /// `/ActualText` for the glyphs that follow, empty once the first of them has it.
    replacement: Option<String>,
}

/// Token of a content stream.
#[derive(Debug, PartialEq)]
enum Token<'a> {
    Number(f64),
    Name(String),
    Text(Vec<u8>),
    Open,
    Close,
    Operator(&'a [u8]),
}

/// Turns the pages of pdfTeX's or LuaTeX's output into scenes.
#[derive(Debug, Clone)]
pub(crate) struct PdfPageTranslator {
    page_count: u32,
    gfx: PageGraphics,
    destinations: DestinationTable,
    /// Bookmarks and the like, which come at the end.
    document: DocumentRecord,
    fonts: BTreeMap<u32, Arc<PageFont>>,
    /// What the objects used on the current page cost so far, see [`MAX_OBJECT_BYTES`].
    used_bytes: usize,
}

/// What the translator needs from its caller.
pub(crate) struct Surroundings<'a> {
    pub(crate) resources: &'a mut ResourceRegistry,
    pub(crate) resolver: &'a mut TexAssetResolver,
    pub(crate) vfs: &'a Vfs,
}

impl PdfPageTranslator {
    pub(crate) fn new() -> Self {
        Self {
            page_count: 0,
            gfx: PageGraphics::new(),
            destinations: DestinationTable::new(),
            document: DocumentRecord::default(),
            fonts: BTreeMap::new(),
            used_bytes: 0,
        }
    }

    pub(crate) const fn page_count(&self) -> u32 {
        self.page_count
    }

    pub(crate) const fn destinations(&self) -> &DestinationTable {
        &self.destinations
    }

    pub(crate) const fn document(&self) -> &DocumentRecord {
        &self.document
    }

    pub(crate) fn warnings(&self) -> &[XdvWarning] {
        self.gfx.warnings()
    }

    /// Translates the page at the end of `pdf`, which is what the file has grown by since the page
    /// before. `info` is the engine's description of the page.
    pub(crate) fn push_page(
        &mut self,
        pdf: &[u8],
        info: &str,
        to: &mut Surroundings<'_>,
    ) -> Result<PageScene, TexBridgeError> {
        let info = PageInfo::parse(info);
        let numbers = self.read_objects(pdf);
        for (number, dictionary) in &info.objects {
            let dictionary = link_references(dictionary);
            self.gfx
                .objects
                .define_object(object_name(*number), &dictionary, None);
        }
        self.load_fonts(info.fonts, to);
        for (font, code, glyph) in info.glyphs {
            if let Some(font) = self.fonts.get_mut(&font)
                && font.glyphs.get(&code) != Some(&glyph)
            {
                Arc::make_mut(font).glyphs.insert(code, glyph);
            }
        }

        let missing = || {
            let message = "TeX wrote no page, as with \\pdfdraftmode=1";
            TexBridgeError::Protocol(message.to_owned())
        };
        let number = info.page.ok_or_else(missing)?;
        let page = self.dictionary(number).ok_or_else(missing)?;
        let media_box = find_entry(&page, "MediaBox").and_then(parse_box);
        let media_box = media_box.unwrap_or(FormBox {
            left: 0.0,
            bottom: 0.0,
            right: Size::US_LETTER.width,
            top: Size::US_LETTER.height,
        });
        let size = Size::new(
            media_box.right - media_box.left,
            media_box.top - media_box.bottom,
        )?;
        self.gfx.begin_page(self.page_count, size);
        self.used_bytes = 0;
        let own: Entries = page
            .iter()
            .filter(|(key, _)| key != "MediaBox" && key != "Rotate")
            .cloned()
            .collect();
        for message in unsupported::put_into("thispage", &own) {
            self.gfx.warn_once(message);
        }

        if let Some(angle) = find_entry(&page, "Rotate") {
            self.gfx.set_page_turn(angle);
        }

        let resources = find_entry(&page, "Resources");
        let resources = resources.and_then(|value| self.gfx.objects.entries(value));
        let content = find_entry(&page, "Contents").and_then(split_reference);
        let content = content.and_then(|(name, _)| self.gfx.objects.stream(name));
        let (_, content) = content.ok_or_else(missing)?;
        self.gfx.pdf_resources = resources.unwrap_or_default();
        if (media_box.left, media_box.bottom) != (0.0, 0.0) {
            let shift = [1.0, 0.0, 0.0, 1.0, -media_box.left, -media_box.bottom];
            self.run_numbers("cm", &shift, to)?;
        }
        self.run_content(&content, 0, to)?;
        self.read_annotations(&page, media_box)?;
        for (number, name) in info.destinations {
            self.read_destination(number, &name, media_box);
        }

        // Nothing later refers to these.
        for number in numbers {
            let name = object_name(number);
            let is_done = self.gfx.objects.entries(&format!("@{name}"));
            if is_done.is_some_and(|entries| {
                let kind = find_entry(&entries, "Type");
                matches!(kind, Some("/Page" | "/Annot")) || is_destination(&entries)
            }) {
                self.gfx.objects.remove(&name);
            }
        }
        if let Some((name, _)) = find_entry(&page, "Contents").and_then(split_reference) {
            self.gfx.objects.remove(name);
        }

        let index = self.page_count;
        self.page_count = self.page_count.saturating_add(1);
        let items = without_magnification(self.gfx.end_page());
        let (items, size) = self
            .gfx
            .turn_page(items, size, index, &mut self.destinations);
        Ok(PageScene::new(index, size, items, to.resources)?)
    }

    /// Reads the bookmarks and the other properties of the document at the end of the file.
    pub(crate) fn push_end(&mut self, pdf: &[u8]) {
        let numbers = self.read_objects(pdf);
        for &number in &numbers {
            let Some(entries) = self.dictionary(number) else {
                continue;
            };
            if find_entry(&entries, "Type") == Some("/Catalog") {
                self.read_catalog(&entries);
            } else if entries.iter().any(|(key, _)| is_banner(key)) {
                self.read_info(&entries);
            }
        }
        for number in numbers {
            self.gfx.objects.remove(&object_name(number));
        }
    }

    fn read_catalog(&mut self, catalog: &Entries) {
        if let Some(outlines) = find_entry(catalog, "Outlines") {
            self.read_outline(outlines);
        }
        if let Some(mode) = find_entry(catalog, "PageMode") {
            self.document.set_page_mode(mode);
        }
        let objects = &self.gfx.objects;
        if let Some(labels) = find_entry(catalog, "PageLabels")
            && !(self.document).set_page_labels(labels, |value| objects.entries(value))
        {
            self.gfx.warn_once(unsupported::PAGE_LABELS.to_owned());
        }
        for message in unsupported::put_into("catalog", catalog) {
            self.gfx.warn_once(message);
        }
    }

    /// Reads the information dictionary, without what TeX adds to it by itself.
    fn read_info(&mut self, info: &Entries) {
        let own = |key: &str| {
            key.starts_with("PTEX.")
                || matches!(key, "Producer" | "CreationDate" | "ModDate" | "Trapped")
        };
        let info: Entries = info.iter().filter(|(key, _)| !own(key)).cloned().collect();
        self.document.add_info(&info);
        for message in unsupported::put_into("docinfo", &info) {
            self.gfx.warn_once(message);
        }
    }

    /// Follows the bookmarks from one to the next, as they are linked in the file.
    fn read_outline(&mut self, outlines: &str) {
        let first = |entries: &Entries| find_entry(entries, "First").map(str::to_owned);
        let root = self.gfx.objects.entries(outlines);
        let mut waiting: Vec<(String, u32)> = root
            .as_ref()
            .and_then(first)
            .map(|id| (id, 0))
            .into_iter()
            .collect();
        let mut seen = BTreeSet::new();
        while let Some((id, level)) = waiting.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(entries) = self.gfx.objects.entries(&id) else {
                continue;
            };
            if let Some(next) = find_entry(&entries, "Next") {
                waiting.push((next.to_owned(), level));
            }
            if let Some(child) = first(&entries) {
                waiting.push((child, level.saturating_add(1)));
            }
            self.read_bookmark(&entries, level);
        }
    }

    fn read_bookmark(&mut self, entries: &Entries, level: u32) {
        let objects = &self.gfx.objects;
        let mut bookmark: Entries = Vec::new();
        for (key, value) in entries {
            let value = match key.as_str() {
                "Title" | "C" | "F" | "Dest" => {
                    let reference = split_reference(value);
                    reference.map_or_else(|| Some(value.clone()), |(name, _)| objects.value(name))
                }
                "A" => objects
                    .entries(value)
                    .map(|action| format!("<<{}>>", write_entries(&action))),
                _ => None,
            };
            bookmark.extend(value.map(|value| (key.clone(), value)));
        }
        let count = find_entry(entries, "Count").and_then(parse_number);
        let state = if count.is_some_and(|count| count > 0.0) {
            "[]"
        } else {
            "[-]"
        };
        let bookmark = format!("{state} {level} <<{}>>", write_entries(&bookmark));
        // The page of the bookmark itself is not known, so it stays until the end is read again.
        if self.document.add_bookmark(&bookmark, u32::MAX, 0.0) && has_unknown_action(&bookmark) {
            self.gfx.warn_once(unsupported::LINK_ACTIONS.to_owned());
        }
    }

    fn dictionary(&self, number: u32) -> Option<Entries> {
        self.gfx
            .objects
            .entries(&format!("@{}", object_name(number)))
    }

    /// Defines the objects in `pdf` and returns their numbers.
    fn read_objects(&mut self, pdf: &[u8]) -> Vec<u32> {
        let mut numbers = Vec::new();
        let mut rest = pdf;
        while let Some(object) = next_object(&mut rest) {
            let dictionary = link_references(&String::from_utf8_lossy(object.value));
            self.gfx.objects.define_object(
                object_name(object.number),
                &dictionary,
                object.data.map(Arc::from),
            );
            numbers.push(object.number);
        }
        numbers
    }

    fn load_fonts(&mut self, fonts: BTreeMap<u32, FontSource>, to: &mut Surroundings<'_>) {
        for (number, source) in fonts {
            if self
                .fonts
                .get(&number)
                .is_some_and(|known| known.source == source)
            {
                continue;
            }
            let (shape, warning) = match &source {
                FontSource::Mapped { name, entry } => {
                    match to.resolver.load_mapped_font(name, entry, to.vfs) {
                        Some(loaded) => (Some(PageFontShape::Tex(loaded.font)), loaded.warning),
                        None => {
                            let warning = format!(
                                "metrics of font `{name}` were not found; its text is missing"
                            );
                            (None, Some(warning))
                        }
                    }
                }
                FontSource::Wide { path, index, .. } => {
                    let loaded = to.resolver.load_native_font(path, *index, to.vfs);
                    (Some(PageFontShape::Wide(loaded.font)), loaded.warning)
                }
                FontSource::Lua { name } => {
                    let warning =
                        format!("font `{name}` is drawn by a program in Lua; its text is missing");
                    (None, Some(warning))
                }
            };
            if let Some(warning) = warning {
                self.gfx.warn_once(warning);
            }
            let font = PageFont {
                source,
                shape,
                glyphs: BTreeMap::new(),
            };
            self.fonts.insert(number, Arc::new(font));
        }
    }

    // ----- Content ---------------------------------------------------------------------------

    fn run(
        &mut self,
        operator: &str,
        operands: &[Operand],
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let mut pictures = Pictures {
            resources: to.resources,
            resolver: Some(to.resolver),
        };
        self.gfx
            .execute(operator, operands, Point::ZERO, &mut pictures)?;
        Ok(())
    }

    fn run_numbers(
        &mut self,
        operator: &str,
        operands: &[f64],
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let operands: Vec<Operand> = operands.iter().copied().map(Operand::Number).collect();
        self.run(operator, &operands, to)
    }

    fn run_content(
        &mut self,
        content: &[u8],
        depth: usize,
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let mut text = Text {
            font: None,
            size: 0.0,
            line: IDENTITY,
            pen: 0.0,
            is_hidden: false,
            replacement: None,
        };
        // Whether each open marked content has a text of its own.
        let mut marked = Vec::new();
        let mut saved_text = Vec::new();
        let mut operands: Vec<Token<'_>> = Vec::new();
        let mut lexer = Lexer { source: content };
        while let Some(token) = lexer.next() {
            let Token::Operator(operator) = token else {
                operands.push(token);
                continue;
            };
            let numbers: Vec<f64> = operands
                .iter()
                .filter_map(|token| match token {
                    Token::Number(value) => Some(*value),
                    _ => None,
                })
                .collect();
            match operator {
                b"BT" => {
                    text.line = IDENTITY;
                    text.pen = 0.0;
                }
                b"ET" => {}
                b"Tf" => {
                    let name = operands.iter().find_map(|token| match token {
                        Token::Name(name) => Some(name.as_str()),
                        _ => None,
                    });
                    let font = name
                        .and_then(font_number)
                        .and_then(|number| self.fonts.get(&number));
                    if font.is_none() {
                        let name = name.unwrap_or_default();
                        self.gfx.warn_once(format!(
                            "font /{name} is not one of TeX's; its text is missing"
                        ));
                    }
                    text.font = font.cloned();
                    text.size = numbers.last().copied().unwrap_or(0.0);
                }
                b"Td" => {
                    if let [x, y] = *numbers.as_slice() {
                        text.line = translated(text.line, x, y);
                        text.pen = 0.0;
                    }
                }
                b"Tm" => {
                    if let Some(matrix) = numbers.first_chunk::<6>() {
                        text.line = *matrix;
                        text.pen = 0.0;
                    }
                }
                b"BMC" | b"BDC" => {
                    // An outer text counts for everything inside.
                    let replacement = actual_text(&operands)
                        .filter(|_| text.replacement.is_none() && shows_once(&lexer));
                    marked.push(replacement.is_some());
                    if replacement.is_some() {
                        text.replacement = replacement;
                    }
                }
                b"EMC" => {
                    if marked.pop() == Some(true) {
                        text.replacement = None;
                    }
                }
                b"TJ" | b"Tj" => self.show(&mut text, &operands, to)?,
                b"Do" => {
                    if let Some(Token::Name(name)) = operands.last() {
                        let name = name.clone();
                        self.use_object(&name, depth, to)?;
                    }
                }
                b"BI" => {
                    self.gfx.warn("ignored an inline image".to_owned());
                    lexer.skip_inline_image();
                }
                b"Tr" => {
                    let mode = numbers.last().copied().unwrap_or(0.0);
                    text.is_hidden = mode == 3.0 || mode == 7.0;
                    if mode != 0.0 {
                        let result = if text.is_hidden {
                            "left out invisible text"
                        } else {
                            "drew stroked text as filled text"
                        };
                        self.gfx.warn_once(result.to_owned());
                    }
                }
                b"'" | b"\"" => {
                    self.gfx
                        .warn_once("left out text that begins a new line".to_owned());
                }
                // Letter and word spacing and the like.
                [b'T', ..] => {
                    if numbers.iter().any(|value| *value != 0.0) {
                        let name = String::from_utf8_lossy(operator).into_owned();
                        self.gfx
                            .warn_once(format!("ignored the PDF text operator `{name}`"));
                    }
                }
                _ => {
                    if operator == b"q" {
                        saved_text.push(text.clone());
                    } else if operator == b"Q"
                        && let Some(saved) = saved_text.pop()
                    {
                        let replacement = text.replacement.take();
                        text = Text {
                            replacement,
                            ..saved
                        };
                    }
                    let operator = String::from_utf8_lossy(operator);
                    let operands = to_operands(&operands);
                    self.run(&operator, &operands, to)?;
                }
            }
            operands.clear();
        }
        Ok(())
    }

    /// Draws the strings of a `TJ` as one run for each word.
    fn show(
        &mut self,
        text: &mut Text,
        operands: &[Token<'_>],
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let Some(font) = text.font.clone() else {
            return Ok(());
        };
        // The size in the file is `scale` times smaller than that of the text.
        let (face, scale) = match (&font.shape, &font.source) {
            (Some(PageFontShape::Tex(font)), _) => match &font.shape {
                TexFontShape::Outline { font, .. } => (font, 1.0),
                TexFontShape::Virtual(_) => {
                    self.gfx
                        .warn_once("a virtual font was used as an outline font".to_owned());
                    return Ok(());
                }
            },
            (Some(PageFontShape::Wide(face)), FontSource::Wide { units, .. }) => {
                (face, units / 1000.0)
            }
            _ => return Ok(()),
        };
        let size = text.size * scale;
        if !(size > 0.0 && size <= 1e5) {
            self.gfx
                .warn("ignored text of an impossible size".to_owned());
            return Ok(());
        }
        let font_id = to.resources.register_font(face.descriptor.clone())?;
        let is_vertical = matches!(
            font.source,
            FontSource::Wide {
                is_vertical: true,
                ..
            }
        );
        // Expanded fonts have a wider matrix, and vertical fonts rotate glyphs 90° clockwise,
        // neither of which runs of glyphs represent directly.
        let effective_line = if is_vertical {
            vertical_matrix(text.line)
        } else {
            text.line
        };
        let [a, b, c, d, x, y] = effective_line;
        let is_upright = [a, b, c, d] == [1.0, 0.0, 0.0, 1.0];
        let base = if is_upright {
            let origin = self.gfx.user_origin();
            Point {
                x: origin.x + x,
                y: origin.y - y,
            }
        } else {
            self.run("q", &[], to)?;
            self.run_numbers("cm", &[a, b, c, d, x, y], to)?;
            self.gfx.user_origin()
        };
        let is_wide = matches!(font.source, FontSource::Wide { .. });

        let is_hidden = text.is_hidden;
        let has_replacement = text.replacement.is_some();
        // How much wider the last character is than the distance that the PDF file moves on.
        let mut excess = 0.0;
        let mut run = Word::new(text.pen);
        for operand in operands {
            match operand {
                Token::Number(value) => {
                    let gap = -value / 1000.0 * text.size;
                    text.pen += gap;
                    let is_kern = has_replacement || (gap - excess).abs() < WORD_GAP * size;
                    excess = 0.0;
                    match run.glyphs.last_mut() {
                        Some(last) if is_kern => last.x_advance += gap as f32,
                        _ => {
                            let next = Word::new(text.pen);
                            let done = std::mem::replace(&mut run, next);
                            if !is_hidden {
                                self.push_word(done, font_id, base, size)?;
                            }
                        }
                    }
                }
                Token::Text(codes) => {
                    for code in codes.chunks(if is_wide { 2 } else { 1 }) {
                        let code = code
                            .iter()
                            .fold(0, |code, byte| code << 8 | u32::from(*byte));
                        let (glyph_id, mut glyph_text, width) = font.glyph(code);
                        // The first glyph stands for the whole text.
                        if let Some(replacement) = &mut text.replacement {
                            glyph_text = std::mem::take(replacement);
                        }
                        let advance = width * text.size;
                        excess = advance * (scale - 1.0);
                        let (above, below) = glyph_extent(Some(face), glyph_id);
                        run.above = run.above.max(above);
                        run.below = run.below.max(below);
                        run.end = text.pen + advance;
                        run.glyphs.push(PositionedGlyph {
                            glyph_id,
                            x_advance: advance as f32,
                            x_offset: 0.0,
                            y_offset: 0.0,
                            unicode_cluster: glyph_text,
                        });
                        text.pen += advance;
                    }
                }
                _ => {}
            }
        }
        if !is_hidden {
            self.push_word(run, font_id, base, size)?;
        }
        if !is_upright {
            self.run("Q", &[], to)?;
        }
        Ok(())
    }

    fn push_word(
        &mut self,
        word: Word,
        font: hlx_scene::FontId,
        base: Point,
        size: f64,
    ) -> Result<(), TexBridgeError> {
        if word.glyphs.is_empty() {
            return Ok(());
        }
        if self.gfx.has_mask() {
            self.gfx
                .warn_once("drew text without its soft mask".to_owned());
        }
        let origin = Point {
            x: canon(base.x + word.start),
            y: canon(base.y),
        };
        let bbox = Rect::new(
            origin.x,
            canon(origin.y - size * word.above),
            canon((word.end - word.start).max(0.0)),
            canon(size * (word.above + word.below)),
        );
        let Ok(bbox) = bbox else {
            self.gfx.warn("dropped text outside of the page".to_owned());
            return Ok(());
        };
        let run = GlyphRun {
            font,
            font_size_pt: size as f32,
            color: self.gfx.fill_color(),
            origin,
            glyphs: word.glyphs,
        };
        self.gfx.push(bbox, SceneKind::GlyphRun(run));
        Ok(())
    }

    // ----- Images and forms ------------------------------------------------------------------

    fn use_object(
        &mut self,
        name: &str,
        depth: usize,
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let reference = self
            .gfx
            .objects
            .resource(&self.gfx.pdf_resources, "XObject", name);
        let object = reference
            .as_deref()
            .and_then(split_reference)
            .and_then(|(name, _)| self.gfx.objects.stream(name));
        let (Some(reference), Some((dictionary, data))) = (reference, object) else {
            self.gfx.warn(format!("ignored the unknown object /{name}"));
            return Ok(());
        };
        if self.used_bytes > MAX_OBJECT_BYTES {
            self.gfx
                .warn_once("a page uses too many forms; the rest is missing".to_owned());
            return Ok(());
        }
        self.used_bytes += data.len().saturating_add(OBJECT_COST);
        let numbers = |key| {
            find_entry(&dictionary, key).map(|value| parse_numbers(value.trim_matches(['[', ']'])))
        };
        // The objects have other numbers after an edit, so they do not belong into the picture.
        let mut resources = vec![("XObject".to_owned(), format!("<</X {reference}>>"))];
        if find_entry(&dictionary, "Subtype") == Some("/Image") {
            let length = |key| numbers(key).and_then(|list| list.first().copied());
            let width = length("Width").unwrap_or(1.0).clamp(1.0, 1e5);
            let height = length("Height").unwrap_or(1.0).clamp(1.0, 1e5);
            // Masks are painted in the current colour.
            let color = color_operator(self.gfx.fill_color(), false);
            let is_mask = find_entry(&dictionary, "ImageMask") == Some("true");
            let content = format!(
                "{} {} 0 0 {} 0 0 cm /X Do",
                if is_mask { color.as_str() } else { "" },
                number(width),
                number(height)
            );
            let pixels = FormBox {
                left: 0.0,
                bottom: 0.0,
                right: width,
                top: height,
            };
            let square = FormBox {
                left: 0.0,
                bottom: 0.0,
                right: 1.0,
                top: 1.0,
            };
            return self.push_picture(&content, &resources, pixels, square, to);
        }

        let matrix = numbers("Matrix").and_then(|list| list.first_chunk::<6>().copied());
        let matrix = matrix.unwrap_or(IDENTITY);
        let Some(bounds) = find_entry(&dictionary, "BBox").and_then(parse_box) else {
            self.gfx.warn(format!("ignored form /{name} without a box"));
            return Ok(());
        };
        let own = find_entry(&dictionary, "Resources");
        let own = own.and_then(|value| self.gfx.objects.entries(value));
        // Included PDF files are compressed, and fonts in them are not TeX's.
        let is_readable = name.starts_with("Fm")
            && find_entry(&dictionary, "Filter").is_none()
            && !has_operator(&data, b"sh")
            && depth < MAX_FORM_DEPTH;
        if is_readable {
            self.run("q", &[], to)?;
            if let Some(group) = find_entry(&dictionary, "Group") {
                self.gfx.begin_layer(group);
            }
            if matrix != IDENTITY {
                self.run_numbers("cm", &matrix, to)?;
            }
            let area = [
                bounds.left,
                bounds.bottom,
                bounds.right - bounds.left,
                bounds.top - bounds.bottom,
            ];
            self.run_numbers("re", &area, to)?;
            self.run("W", &[], to)?;
            self.run("n", &[], to)?;
            // Without resources of its own, a form uses those of the page.
            let outer = own.map(|own| std::mem::replace(&mut self.gfx.pdf_resources, own));
            self.run_content(&data, depth + 1, to)?;
            if let Some(outer) = outer {
                self.gfx.pdf_resources = outer;
            }
            return self.run("Q", &[], to);
        }
        // pdfTeX writes its own fonts at the end of the document, so the picture lacks them.
        if name.starts_with("Fm") && self.gfx.objects.misses_fonts(&reference, has_text) {
            self.gfx.warn(format!(
                "text in form /{name} is not drawn, only its graphics"
            ));
        }
        if own.is_none() {
            merge_entries(&mut resources, self.gfx.pdf_resources.clone());
            merge_entries(
                &mut resources,
                vec![("XObject".to_owned(), format!("<</X {reference}>>"))],
            );
        }
        let area = transformed_box(matrix, bounds);
        self.push_picture("/X Do", &resources, area, area, to)
    }

    /// Places a picture of `area` of `content` into `target`, a box in the current coordinates.
    fn push_picture(
        &mut self,
        content: &str,
        resources: &Entries,
        area: FormBox,
        target: FormBox,
        to: &mut Surroundings<'_>,
    ) -> Result<(), TexBridgeError> {
        let mut content = content.to_owned();
        let mut resources = resources.clone();
        if self.gfx.has_mask() {
            let Some((operators, entry)) = self.gfx.mask_operators() else {
                self.gfx
                    .warn("dropped a picture with an invalid soft mask".to_owned());
                return Ok(());
            };
            if self.gfx.objects.misses_fonts(&entry.1, has_text) {
                self.gfx.warn_once(
                    "text in a soft mask is missing, and with it what it would show".to_owned(),
                );
            }
            let x = (area.right - area.left) / (target.right - target.left);
            let y = (area.top - area.bottom) / (target.top - target.bottom);
            content = format!(
                "{x} 0 0 {y} 0 0 cm {operators}{} 0 0 {} 0 0 cm {content}",
                x.recip(),
                y.recip()
            );
            resources.retain(|(category, _)| category != "ExtGState");
            resources.push(entry);
        }
        let picture = self.gfx.objects.picture(&content, &resources, area, None);
        let mut pictures = Pictures {
            resources: to.resources,
            resolver: Some(to.resolver),
        };
        let Some(image_id) = picture.and_then(|picture| pictures.add(picture)) else {
            self.gfx.warn("dropped an empty or huge picture".to_owned());
            return Ok(());
        };
        let origin = self.gfx.user_origin();
        let dest_rect = Rect::new(
            canon(origin.x + target.left),
            canon(origin.y - target.top),
            canon(target.right - target.left),
            canon(target.top - target.bottom),
        )?;
        self.gfx.push(
            dest_rect,
            SceneKind::Image(ImageItem {
                image_id,
                dest_rect,
                transform: Transform2D::IDENTITY,
            }),
        );
        Ok(())
    }

    // ----- Links -----------------------------------------------------------------------------

    fn read_annotations(
        &mut self,
        page: &Entries,
        media_box: FormBox,
    ) -> Result<(), TexBridgeError> {
        let mut list = find_entry(page, "Annots").unwrap_or_default().to_owned();
        if let Some(entry) = list.strip_prefix('@') {
            list = self.gfx.objects.value(entry.trim()).unwrap_or_default();
        }
        for reference in list
            .split(['[', ']', ' ', '\n'])
            .filter(|part| part.starts_with('@'))
        {
            let Some(entries) = self.gfx.objects.entries(reference) else {
                continue;
            };
            let mut dictionary = format!("<<{}>>", write_entries(&entries));
            // The action may be an object of its own.
            if let Some(action) =
                find_entry(&entries, "A").and_then(|a| self.gfx.objects.entries(a))
            {
                let mut entries = entries.clone();
                let action = write_entries(&action);
                merge_entries(
                    &mut entries,
                    vec![("A".to_owned(), format!("<<{action}>>"))],
                );
                dictionary = format!("<<{}>>", write_entries(&entries));
            }
            if let Some(message) = unsupported::annotation(&dictionary) {
                self.gfx.warn_once(message);
            }
            let area = find_entry(&entries, "Rect").and_then(parse_box);
            let (Some(target), Some(area)) = (parse_link_target(&dictionary), area) else {
                continue;
            };
            let rect = Rect::new(
                canon(area.left - media_box.left),
                canon(media_box.top - area.top),
                canon(area.right - area.left),
                canon(area.top - area.bottom),
            )?;
            self.gfx
                .push_link(rect, target, parse_link_border(&dictionary));
        }
        Ok(())
    }

    fn read_destination(&mut self, number: u32, name: &str, media_box: FormBox) {
        let Some(name) = string_value(&format!("/D ({name})"), "D") else {
            return;
        };
        let entries = self.dictionary(number).unwrap_or_default();
        let position = find_entry(&entries, "D").unwrap_or_default();
        let view = position
            .trim_matches(['[', ']'])
            .split_once('/')
            .map_or("", |(_, view)| view);
        let (kind, numbers) = view.split_once(char::is_whitespace).unwrap_or((view, ""));
        let numbers: Vec<Option<f64>> = numbers.split_whitespace().map(parse_number).collect();
        let top = match kind {
            "XYZ" => numbers.get(1),
            "FitH" | "FitBH" => numbers.first(),
            "FitR" => numbers.get(3),
            _ => None,
        };
        let top = top.copied().flatten().unwrap_or(media_box.top);
        let y = canon((media_box.top - top).max(0.0));
        self.destinations.insert(name, (self.page_count, y));
    }
}

impl PageFont {
    /// Returns the glyph, the text and the width in em of a character.
    fn glyph(&self, code: u32) -> (u32, String, f64) {
        let info = self.glyphs.get(&code);
        let text = info.map(|info| info.text.clone()).unwrap_or_default();
        match &self.shape {
            Some(PageFontShape::Tex(font)) => {
                let glyph = match &font.shape {
                    TexFontShape::Outline { glyphs, .. } => glyphs.get(code as usize).cloned(),
                    TexFontShape::Virtual(_) => None,
                };
                let EncodedGlyph { glyph, text: known } = glyph.unwrap_or_default();
                let text = if text.is_empty() { known } else { text };
                let width = info.map_or_else(|| font.pdf_width(code), |info| info.width);
                (u32::from(glyph), text, width)
            }
            Some(PageFontShape::Wide(face)) => {
                let width = info.map_or(0.0, |info| info.width);
                (face.glyph_at(code), text, width)
            }
            None => (0, text, 0.0),
        }
    }
}

/// Reads the UTF-16 text of a character in hexadecimal digits, as in a `/ToUnicode`.
fn utf16_text(digits: &str) -> String {
    let units: Option<Vec<u16>> = digits
        .as_bytes()
        .chunks(4)
        .map(|unit| u16::from_str_radix(std::str::from_utf8(unit).ok()?, 16).ok())
        .collect();
    String::from_utf16(&units.unwrap_or_default()).unwrap_or_default()
}

/// Returns the `/ActualText` in the property list of a marked content.
fn actual_text(operands: &[Token<'_>]) -> Option<String> {
    let at = operands
        .iter()
        .position(|token| matches!(token, Token::Name(name) if name == "ActualText"))?;
    match operands.get(at + 1)? {
        Token::Text(bytes) => Some(text_string(bytes)),
        _ => None,
    }
}

/// Whether the marked content that begins at `lexer` shows text once. Only then can a run of glyphs
/// take over its `/ActualText`. Longer ones, such as formulas, keep the texts of their glyphs.
fn shows_once(lexer: &Lexer<'_>) -> bool {
    let mut lexer = lexer.clone();
    let (mut depth, mut shown) = (0, 0);
    for _ in 0..MAX_MARKED_TOKENS {
        match lexer.next() {
            Some(Token::Operator(b"BMC" | b"BDC")) => depth += 1,
            Some(Token::Operator(b"EMC")) if depth > 0 => depth -= 1,
            Some(Token::Operator(b"EMC")) => return shown == 1,
            Some(Token::Operator(b"Tj" | b"TJ" | b"Do")) => shown += 1,
            Some(_) => {}
            None => return false,
        }
        if shown > 1 {
            return false;
        }
    }
    false
}

/// Tokens in which the end of a marked content with a text is looked for.
const MAX_MARKED_TOKENS: usize = 1000;

/// Whether this key of an information dictionary is one that only pdfTeX and LuaTeX write.
fn is_banner(key: &str) -> bool {
    key.eq_ignore_ascii_case("PTEX.Fullbanner")
}

/// Glyphs without a space between them.
struct Word {
    start: f64,
    end: f64,
    above: f64,
    below: f64,
    glyphs: Vec<PositionedGlyph>,
}

impl Word {
    const fn new(start: f64) -> Self {
        Self {
            start,
            end: start,
            above: 0.0,
            below: 0.0,
            glyphs: Vec::new(),
        }
    }
}

fn canon(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

/// Takes a page out of the group that `\magnification` puts it into, so that its words can be found
/// and compared one by one.
fn without_magnification(mut items: Vec<SceneItem>) -> Vec<SceneItem> {
    let is_scale = |group: &GroupItem| {
        let [a, b, c, d, ..] = group.transform.as_array();
        a == d && a > 0.0 && b == 0.0 && c == 0.0 && group.clip.is_none() && !group.is_layer()
    };
    let position = items
        .iter()
        .position(|item| !matches!(item.kind, SceneKind::LinkAnnotation(_)));
    let Some(position) = position else {
        return items;
    };
    if !matches!(&items[position].kind, SceneKind::Group(group) if is_scale(group)) {
        return items;
    }
    let item = items.remove(position);
    let magnified = match item.kind {
        SceneKind::Group(group) => {
            let transform = group.transform;
            let children = group.children.into_iter();
            children.map(|child| magnify(child, transform)).collect()
        }
        kind => vec![SceneItem { kind, ..item }],
    };
    items.splice(position..position, magnified);
    items
}

/// Applies a `transform` that only scales and moves to `item`.
fn magnify(mut item: SceneItem, transform: Transform2D) -> SceneItem {
    let scale = transform.a();
    let point = |x: f64, y: f64| Point {
        x: canon(scale * x + transform.e()),
        y: canon(scale * y + transform.f()),
    };
    let corner = point(item.bbox.x, item.bbox.y);
    let bbox = Rect {
        x: corner.x,
        y: corner.y,
        width: scale * item.bbox.width,
        height: scale * item.bbox.height,
    };
    if let SceneKind::GlyphRun(run) = &mut item.kind {
        run.origin = point(run.origin.x, run.origin.y);
        run.font_size_pt = (f64::from(run.font_size_pt) * scale) as f32;
        for glyph in &mut run.glyphs {
            for length in [
                &mut glyph.x_advance,
                &mut glyph.x_offset,
                &mut glyph.y_offset,
            ] {
                *length = (f64::from(*length) * scale) as f32;
            }
        }
        return SceneItem { bbox, ..item };
    }
    let group = GroupItem {
        transform,
        clip: None,
        clip_rule: FillRule::NonZero,
        opacity: 1.0,
        compositing: Compositing::default(),
        children: vec![item.clone()],
    };
    SceneItem {
        bbox,
        struct_tag: None,
        kind: SceneKind::Group(group),
        ..item
    }
}

/// Moves the origin of the matrix `[a, b, c, d, e, f]` by `x` and `y` in its own coordinates.
fn translated([a, b, c, d, e, f]: [f64; 6], x: f64, y: f64) -> [f64; 6] {
    [a, b, c, d, a * x + c * y + e, b * x + d * y + f]
}

/// Composes `local` followed by `outer` in PDF row-vector matrix convention (`p * local * outer`).
fn concat_matrix(local: [f64; 6], outer: [f64; 6]) -> [f64; 6] {
    let [la, lb, lc, ld, le, lf] = local;
    let [oa, ob, oc, od, oe, of] = outer;
    [
        canon(la * oa + lb * oc),
        canon(la * ob + lb * od),
        canon(lc * oa + ld * oc),
        canon(lc * ob + ld * od),
        canon(le * oa + lf * oc + oe),
        canon(le * ob + lf * od + of),
    ]
}

/// Rotates a PDF text matrix 90° clockwise for vertical writing mode (WMode 1).
fn vertical_matrix(line: [f64; 6]) -> [f64; 6] {
    concat_matrix(VERTICAL_MATRIX, line)
}

fn transformed_box(matrix: [f64; 6], area: FormBox) -> FormBox {
    let corners = [
        (area.left, area.bottom),
        (area.right, area.bottom),
        (area.left, area.top),
        (area.right, area.top),
    ]
    .map(|(x, y)| {
        let moved = translated(matrix, x, y);
        (moved[4], moved[5])
    });
    let fold = |pick: fn(f64, f64) -> f64, start: f64| {
        corners.iter().fold((start, start), |(x, y), corner| {
            (pick(x, corner.0), pick(y, corner.1))
        })
    };
    let (left, bottom) = fold(f64::min, f64::INFINITY);
    let (right, top) = fold(f64::max, f64::NEG_INFINITY);
    FormBox {
        left,
        bottom,
        right,
        top,
    }
}

/// Reads `[left bottom right top]`.
fn parse_box(value: &str) -> Option<FormBox> {
    let numbers = parse_numbers(value.trim().trim_matches(['[', ']']));
    let [a, b, c, d] = *numbers.as_slice() else {
        return None;
    };
    Some(FormBox {
        left: a.min(c),
        bottom: b.min(d),
        right: a.max(c),
        top: b.max(d),
    })
}

/// Number of a font named `F12`, after which TeX may add a prefix of the document.
fn font_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('F')?;
    let end = digits
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(digits.len());
    digits.get(..end)?.parse().ok()
}

// ----- Objects -------------------------------------------------------------------------------

struct RawObject<'a> {
    number: u32,
    value: &'a [u8],
    data: Option<&'a [u8]>,
}

/// Whether an object is the target of links. Actions also have a `/D`, and bookmarks need them later.
fn is_destination(entries: &Entries) -> bool {
    find_entry(entries, "D").is_some() && find_entry(entries, "S").is_none()
}

/// Name of object `number` among [`crate::pdf_objects::PdfObjects`].
fn object_name(number: u32) -> String {
    format!("o{number}")
}

/// Takes the first complete `1 0 obj ... endobj` from `source`.
fn next_object<'a>(source: &mut &'a [u8]) -> Option<RawObject<'a>> {
    loop {
        let at = find(source, b" 0 obj")?;
        let (before, after) = source.split_at(at);
        let after = &after[b" 0 obj".len()..];
        let digits = before.iter().rev().take_while(|b| b.is_ascii_digit());
        let start = before.len() - digits.count();
        let number = std::str::from_utf8(&before[start..]).ok()?.parse().ok();
        *source = after;
        let Some(number) = number else {
            continue;
        };
        // The value ends at `stream` or `endobj` outside of strings.
        let length = keyword_after_value(after)?;
        let (value, rest) = after.split_at(length);
        let Some(rest) = rest.strip_prefix(b"stream") else {
            *source = rest;
            return Some(RawObject {
                number,
                value: value.trim_ascii(),
                data: None,
            });
        };
        let rest = rest.strip_prefix(b"\r").unwrap_or(rest);
        let rest = rest.strip_prefix(b"\n").unwrap_or(rest);
        let length = stream_length(&String::from_utf8_lossy(value));
        let is_end = |length: &usize| {
            rest.get(*length..)
                .is_some_and(|tail| tail.trim_ascii_start().starts_with(b"endstream"))
        };
        // Objects that were copied from other files may have their length elsewhere.
        let length = match length.filter(is_end) {
            Some(length) => length,
            None => find(rest, b"endstream")?,
        };
        let (data, rest) = rest.split_at(length);
        *source = rest;
        return Some(RawObject {
            number,
            value: value.trim_ascii(),
            data: Some(data),
        });
    }
}

/// Direct `/Length` of a stream dictionary.
fn stream_length(dictionary: &str) -> Option<usize> {
    let entries = parse_entries(dictionary)?;
    find_entry(&entries, "Length")?.trim().parse().ok()
}

fn find(source: &[u8], pattern: &[u8]) -> Option<usize> {
    source
        .windows(pattern.len())
        .position(|part| part == pattern)
}

/// Position of the first `stream` or `endobj` that is not part of a string.
fn keyword_after_value(source: &[u8]) -> Option<usize> {
    let mut at = 0;
    while let Some(byte) = source.get(at) {
        match byte {
            b'(' => at += string_length(&source[at..]).max(1),
            b's' if source[at..].starts_with(b"stream") => return Some(at),
            b'e' if source[at..].starts_with(b"endobj") => return Some(at),
            b'/' => {
                let name = &source[at + 1..];
                let end = name.iter().position(|b| is_space(*b) || is_delimiter(*b));
                at += 1 + end.unwrap_or(name.len());
            }
            _ => at += 1,
        }
    }
    None
}

/// Writes references such as `12 0 R` as `@o12`, the way [`crate::pdf_objects`] knows them.
fn link_references(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut linked = String::with_capacity(source.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'(' {
            at += string_length(&bytes[at..]).max(1);
            continue;
        }
        let is_start = at == 0 || is_space(bytes[at - 1]) || is_delimiter(bytes[at - 1]);
        if byte.is_ascii_digit()
            && is_start
            && let Some((number, length)) = reference(&bytes[at..])
        {
            linked.push_str(&source[copied..at]);
            linked.push_str(&format!("@{}", object_name(number)));
            at += length;
            copied = at;
            continue;
        }
        at += 1;
    }
    linked.push_str(source.get(copied..).unwrap_or_default());
    linked
}

/// Reads `12 0 R` at the start of `source`, and returns the number and the length.
fn reference(source: &[u8]) -> Option<(u32, usize)> {
    let digits = source.iter().take_while(|b| b.is_ascii_digit()).count();
    let number = std::str::from_utf8(&source[..digits]).ok()?.parse().ok()?;
    let rest = source[digits..].strip_prefix(b" ")?;
    let generation = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let rest = rest[generation..].strip_prefix(b" R")?;
    let is_end = rest
        .first()
        .is_none_or(|b| is_space(*b) || is_delimiter(*b));
    (generation > 0 && is_end).then_some((number, digits + generation + 3))
}

// ----- Content streams -----------------------------------------------------------------------

#[derive(Clone)]
struct Lexer<'a> {
    source: &'a [u8],
}

impl<'a> Lexer<'a> {
    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let byte = *self.source.first()?;
            let rest = &self.source[1..];
            match byte {
                b'%' => {
                    let end = rest.iter().position(|b| matches!(b, b'\n' | b'\r'));
                    self.source = &rest[end.unwrap_or(rest.len())..];
                }
                b'(' => {
                    let length = string_length(self.source).max(1);
                    let text = read_literal_string(&self.source[1..length]).unwrap_or_default();
                    self.source = &self.source[length..];
                    return Some(Token::Text(text));
                }
                // Property lists are read as the names and values in them.
                b'<' if rest.first() == Some(&b'<') => self.source = &rest[1..],
                b'<' => {
                    let end = rest.iter().position(|b| *b == b'>');
                    let end = end.map_or(rest.len(), |end| end + 1);
                    let text = read_hex_string(&rest[..end]).unwrap_or_default();
                    self.source = &rest[end..];
                    return Some(Token::Text(text));
                }
                b'[' => {
                    self.source = rest;
                    return Some(Token::Open);
                }
                b']' => {
                    self.source = rest;
                    return Some(Token::Close);
                }
                b'/' => {
                    self.source = rest;
                    let name = self.word();
                    return Some(Token::Name(String::from_utf8_lossy(name).into_owned()));
                }
                _ if is_space(byte) || is_delimiter(byte) => self.source = rest,
                _ => {
                    let word = self.word();
                    let number = std::str::from_utf8(word).ok().and_then(parse_number);
                    return Some(number.map_or(Token::Operator(word), Token::Number));
                }
            }
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let end = self
            .source
            .iter()
            .position(|b| is_space(*b) || is_delimiter(*b))
            .unwrap_or(self.source.len());
        let (word, rest) = self.source.split_at(end);
        self.source = rest;
        word
    }

    fn skip_inline_image(&mut self) {
        let mut rest = self.source;
        while let Some(at) = find(rest, b"EI") {
            let before = at.checked_sub(1).and_then(|at| rest.get(at));
            let after = rest.get(at + 2);
            let is_end = before.is_none_or(|b| is_space(*b)) && after.is_none_or(|b| is_space(*b));
            rest = &rest[at + 2..];
            if is_end {
                self.source = rest;
                return;
            }
        }
        self.source = &[];
    }
}

fn has_operator(content: &[u8], wanted: &[u8]) -> bool {
    let mut lexer = Lexer { source: content };
    std::iter::from_fn(|| lexer.next()).any(|token| token == Token::Operator(wanted))
}

fn has_text(content: &[u8]) -> bool {
    has_operator(content, b"Tf")
}

fn to_operands(tokens: &[Token<'_>]) -> Vec<Operand> {
    let mut operands = Vec::new();
    let mut array: Option<Vec<f64>> = None;
    for token in tokens {
        match (token, &mut array) {
            (Token::Open, _) => array = Some(Vec::new()),
            (Token::Close, _) => operands.push(Operand::Array(array.take().unwrap_or_default())),
            (Token::Number(value), Some(array)) => array.push(*value),
            (_, Some(_)) => {}
            (Token::Number(value), None) => operands.push(Operand::Number(*value)),
            (Token::Name(name), None) => operands.push(Operand::Name(name.clone())),
            (Token::Text(_) | Token::Operator(_), None) => operands.push(Operand::Other),
        }
    }
    operands
}

#[cfg(test)]
#[path = "pdf_page_tests.rs"]
mod tests;

#[cfg(test)]
mod vertical_tests {
    use super::*;

    fn page_pdf(content: &str) -> Vec<u8> {
        let stream = format!(
            "2 0 obj\n<</Length {}>>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        );
        format!(
            "%PDF-1.5\n1 0 obj\n<</Type/Page/MediaBox[0 0 200 200]/Contents 2 0 R/Resources<<>>>>\nendobj\n{stream}"
        )
        .into_bytes()
    }

    #[test]
    fn vertical_matrix_rotates_identity_and_translation_clockwise() {
        assert_eq!(vertical_matrix(IDENTITY), [0.0, -1.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(
            vertical_matrix([1.0, 0.0, 0.0, 1.0, 42.0, 120.0]),
            [0.0, -1.0, 1.0, 0.0, 42.0, 120.0]
        );
    }

    #[test]
    fn vertical_matrix_composes_with_scaled_and_rotated_lines_without_negative_zero() {
        let scaled = [2.0, 0.0, 0.0, 1.5, 10.0, 20.0];
        let result = vertical_matrix(scaled);
        assert_eq!(result, [0.0, -1.5, 2.0, 0.0, 10.0, 20.0]);
        for entry in result {
            assert!(!(entry == 0.0 && entry.is_sign_negative()));
        }

        // Rotating 90° counterclockwise then applying vertical clockwise 90° cancels out.
        let ccw = [0.0, 1.0, -1.0, 0.0, 5.0, 6.0];
        assert_eq!(vertical_matrix(ccw), [1.0, 0.0, 0.0, 1.0, 5.0, 6.0]);
    }

    #[test]
    fn vertical_wide_font_is_rotated_without_horizontal_warning() {
        let mut reader = PdfPageTranslator::new();
        let mut vfs = Vfs::new();
        let font = include_bytes!("../../hlx-backend/assets/DejaVuSerif.ttf");
        vfs.mount_file("f.ttf", font.to_vec()).unwrap();
        let config = crate::backend::TexBridgeConfig {
            allow_system_tex_search: false,
            ..crate::backend::TexBridgeConfig::default()
        };
        let mut resolver = TexAssetResolver::from_config(&config);
        let mut resources = ResourceRegistry::new();
        let info = "P\t1\nW\t1\tf.ttf\t0\t1000\t1\nG\t1\t36\t7220\t0041\n";
        let pdf = page_pdf("BT /F1 10 Tf 1 0 0 1 20 150 Tm <0024>Tj ET");

        let page = reader
            .push_page(
                &pdf,
                info,
                &mut Surroundings {
                    vfs: &vfs,
                    resolver: &mut resolver,
                    resources: &mut resources,
                },
            )
            .unwrap();

        assert!(
            reader.warnings().iter().all(|w| !w
                .message
                .contains("drew vertical text of a font horizontally")),
            "unexpected vertical warning: {:?}",
            reader.warnings()
        );
        let group = page
            .items
            .iter()
            .find_map(|item| match &item.kind {
                SceneKind::Group(group) => Some(group),
                _ => None,
            })
            .expect("vertical text should be wrapped in a rotated group");
        let [a, b, c, d, ..] = group.transform.as_array();
        assert_eq!([a, b, c, d], [0.0, 1.0, -1.0, 0.0]);
    }
}
