//! Pages with PostScript in their specials, as `dvips` prints them.
//!
//! The code in specials may do anything to the text around it: turn it, clip it, or move it to where
//! a later special says. So the whole page becomes one program for [`hlx_ps::run_page`], in which each
//! piece of text between two specials has a mark. The program says where the pieces go, and the
//! translator then draws them like those of any other page.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;

use hlx_ps::{FontSource, Note, PART_END, PageGlyph};
use hlx_scene::{Color, ContentHash, FontId, ImageFormat, Size};

use crate::fonts::OutlineFont;
use crate::graphics::color_operator;
use crate::line_specials::{LineDrawing, is_line_special};
use crate::pdf_objects::{Entries, find_entry, parse_entries};
use crate::postscript::{Placement, parse_command, product};

type Matrix = [f64; 6];

/// Dots per inch of the coordinates in the program, as in the settings of TeX Live. Places are not
/// rounded to whole dots, though.
const RESOLUTION: f64 = 600.0;
const SP_PER_BP: f64 = 65_781.76;

/// Memory for headers, which stay for the whole document.
const MAX_HEADERS: usize = 32 << 20;

/// Something that a page shows besides what its PostScript draws.
#[derive(Debug, Clone)]
pub(crate) struct Draw {
    /// Where, in units of the DVI file.
    pub(crate) at: (i64, i64),
    pub(crate) what: Content,
}

#[derive(Debug, Clone)]
pub(crate) enum Content {
    Char {
        font: FontId,
        face: Option<Arc<OutlineFont>>,
        glyph: u32,
        text: String,
        size: i32,
        advance: i32,
    },
    Rule {
        height: i32,
        width: i32,
    },
    Image {
        image: (ImageFormat, Size, ContentHash),
        page: u32,
        size: Size,
        matrix: Matrix,
    },
    /// A PostScript figure.
    Figure {
        image: (ImageFormat, Size, ContentHash),
        placement: Placement,
    },
}

/// What `dvips` puts before the pages.
#[derive(Debug, Clone, Default)]
pub(crate) struct Prologue {
    /// Files, in the order in which they are asked for.
    names: BTreeSet<String>,
    files: Vec<Arc<[u8]>>,
    /// Code from specials that begin with `!`.
    literals: Vec<Arc<str>>,
    size: usize,
    /// Whether code runs on every page, also on those without any of their own.
    has_hooks: bool,
    /// Whether the code changes what showing text does.
    pub(crate) captures_text: bool,
    /// Whether the code changes figures, as `psfrag` does. They are then part of the program.
    pub(crate) changes_figures: bool,
}

impl Prologue {
    /// Takes note of the headers among the `specials` of a page. Returns problems.
    pub(crate) fn read(
        &mut self,
        specials: &[Vec<u8>],
        load: &mut dyn FnMut(&str) -> Option<Arc<[u8]>>,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        for special in specials {
            let special = String::from_utf8_lossy(special);
            let special = special.trim();
            if let Some(code) = special.strip_prefix('!') {
                if self.size + code.len() <= MAX_HEADERS {
                    self.look_at(code.as_bytes());
                    self.literals.push(Arc::from(code));
                }
            } else if let Some(name) = header_name(special) {
                if self.names.contains(name) {
                    continue;
                }
                match load(name) {
                    Some(file) if self.size + file.len() <= MAX_HEADERS => {
                        self.look_at(&file);
                        self.changes_figures |= name.ends_with("psfrag.pro");
                        self.files.push(file);
                    }
                    Some(_) => problems.push("the PostScript headers are too large".to_owned()),
                    None => problems.push(format!("the PostScript header `{name}` is missing")),
                }
                self.names.insert(name.to_owned());
            }
        }
        problems
    }

    fn look_at(&mut self, code: &[u8]) {
        self.size += code.len();
        let has = |word: &[u8]| code.windows(word.len()).any(|part| part == word);
        self.has_hooks |= has(b"bop-hook") || has(b"eop-hook");
        self.captures_text |= has(b"/show");
    }

    /// Whether a page with these specials has to run as a program.
    pub(crate) fn needs_program(&self, specials: &[Vec<u8>]) -> bool {
        self.has_hooks
            || specials.iter().any(|special| {
                let special = String::from_utf8_lossy(special);
                let special = special.trim();
                special.starts_with('"')
                    || is_line_special(special)
                    || postscript(special).is_some() && parse_command(special).is_none()
            })
    }
}

/// The file in `header=file` or `header={file} pre={...}`.
fn header_name(special: &str) -> Option<&str> {
    let value = special.strip_prefix("header")?.trim_start();
    let value = value.strip_prefix('=')?.trim_start();
    let name = match value.strip_prefix(['{', '(']) {
        Some(rest) => rest.split(['}', ')']).next()?,
        None => value,
    };
    Some(name.trim()).filter(|name| !name.is_empty())
}

/// The code of a `ps:` special. `PST:` is for viewers that know PSTricks, and has the same.
fn postscript(special: &str) -> Option<&str> {
    special
        .strip_prefix("ps:")
        .or_else(|| special.strip_prefix("PST:"))
}

/// A page on its way to a program.
#[derive(Debug, Clone)]
pub(crate) struct PageProgram {
    /// Dots per unit of the DVI file.
    dots: f64,
    code: Vec<u8>,
    /// What each mark stands for.
    pub(crate) runs: Vec<Vec<Draw>>,
    current: Vec<Draw>,
    fonts: PageFonts,
    captures_text: bool,
    lines: LineDrawing,
    /// Thousandths by which the document is enlarged.
    magnification: u32,
}

/// Fonts for code that shows text in its own way. Each has up to 256 glyphs of a font file.
#[derive(Debug, Clone, Default)]
struct PageFonts {
    glyphs: Vec<Vec<(Arc<OutlineFont>, u32, String)>>,
    /// Font and code by content of the file and glyph.
    codes: HashMap<(ContentHash, u32), (usize, u8)>,
}

impl PageFonts {
    fn code(&mut self, face: &Arc<OutlineFont>, glyph: u32, text: &str) -> (usize, u8) {
        let key = (face.descriptor.content_hash, glyph);
        if let Some(known) = self.codes.get(&key) {
            return *known;
        }
        if self.glyphs.last().is_none_or(|font| font.len() >= 256) {
            self.glyphs.push(Vec::new());
        }
        let font = self.glyphs.len() - 1;
        let code = self.glyphs[font].len() as u8;
        self.glyphs[font].push((Arc::clone(face), glyph, text.to_owned()));
        self.codes.insert(key, (font, code));
        (font, code)
    }
}

impl PageProgram {
    pub(crate) fn new(dvi_to_pt: f64, magnification: u32, captures_text: bool) -> Self {
        Self {
            dots: dvi_to_pt * RESOLUTION / 72.0,
            code: Vec::new(),
            runs: Vec::new(),
            current: Vec::new(),
            fonts: PageFonts::default(),
            captures_text,
            lines: LineDrawing::default(),
            magnification,
        }
    }

    pub(crate) fn draw(&mut self, draw: Draw) {
        self.current.push(draw);
    }

    /// Ends the piece of text, after which TeX is at `at`.
    fn end_run(&mut self, at: (i64, i64)) {
        let run = std::mem::take(&mut self.current);
        let Some(first) = run.first() else {
            return;
        };
        self.go_to(first.at);
        if self.captures_text {
            self.code.push(b'{');
            for draw in &run {
                self.show(draw);
            }
            self.code.push(b'}');
        }
        let command = if self.captures_text {
            "hlx@text"
        } else {
            "hlx@content"
        };
        let _ = writeln!(self.code, "{} {command}", self.runs.len());
        self.runs.push(run);
        self.go_to(at);
    }

    fn go_to(&mut self, (h, v): (i64, i64)) {
        let (x, y) = (h as f64 * self.dots, v as f64 * self.dots);
        let _ = writeln!(self.code, "{x:.4} {y:.4} a");
    }

    /// Writes code that shows a part of the text itself.
    fn show(&mut self, draw: &Draw) {
        let dots = self.dots;
        match &draw.what {
            Content::Char {
                face: Some(face),
                glyph,
                text,
                size,
                ..
            } => {
                let (font, code) = self.fonts.code(face, *glyph, text);
                let size = f64::from(*size) * dots;
                self.go_to(draw.at);
                let _ = writeln!(
                    self.code,
                    "hlx@F{font}[{size:.3} 0 0 {:.3} 0 0]makefont setfont<{code:02x}>p",
                    -size
                );
            }
            Content::Rule { height, width } => {
                let (width, height) = (f64::from(*width) * dots, f64::from(*height) * dots);
                self.code.extend_from_slice("gsave newpath ".as_bytes());
                self.go_to(draw.at);
                let _ = writeln!(
                    self.code,
                    "{width:.2} 0 rlineto 0 {:.2} rlineto {:.2} 0 rlineto fill grestore",
                    -height, -width
                );
            }
            Content::Char { .. } | Content::Image { .. } | Content::Figure { .. } => {}
        }
    }

    pub(crate) fn set_color(&mut self, color: Color, at: (i64, i64)) {
        self.end_run(at);
        self.code.extend_from_slice(color_command(color).as_bytes());
    }

    /// Adds the code of a special, and returns whether it has any.
    pub(crate) fn special(&mut self, special: &str, at: (i64, i64)) -> bool {
        if let Some(code) = special.strip_prefix('"') {
            self.end_run(at);
            self.go_to(at);
            self.add(&format!("@beginspecial @setspecial {code}\n@endspecial"));
            return true;
        }
        if is_line_special(special) {
            self.end_run(at);
            self.go_to(at);
            let place = (at.0 as f64 * self.dots, at.1 as f64 * self.dots);
            let resolution = RESOLUTION * f64::from(self.magnification) / 1000.0;
            let code = self.lines.special(special, place, resolution);
            self.add(&code);
            return true;
        }
        let Some(code) = postscript(special) else {
            return false;
        };
        self.end_run(at);
        let Some(code) = code.strip_prefix(':') else {
            self.go_to(at);
            self.add(code);
            self.go_to(at);
            return true;
        };
        if let Some(code) = code
            .strip_prefix("[begin]")
            .or_else(|| code.strip_prefix("[nobreak]"))
        {
            self.go_to(at);
            self.add(code);
        } else {
            self.add(code.strip_prefix("[end]").unwrap_or(code));
        }
        true
    }

    /// Adds a PostScript file with the `options` of its special, such as `llx=0 clip`.
    pub(crate) fn figure(&mut self, options: &str, file: &[u8], at: (i64, i64)) {
        self.end_run(at);
        self.go_to(at);
        self.code.extend_from_slice(b"@beginspecial ");
        let options = options.replace('=', " = ");
        let words: Vec<&str> = options.split_ascii_whitespace().collect();
        for (index, word) in words.iter().enumerate() {
            match (*word, words.get(index + 1..index + 3)) {
                ("clip", _) => self.code.extend_from_slice(b"@clip "),
                (
                    "hoffset" | "voffset" | "hscale" | "vscale" | "hsize" | "vsize" | "angle"
                    | "llx" | "lly" | "urx" | "ury" | "rwi" | "rhi",
                    Some(["=", value]),
                ) => {
                    if let Ok(value) = value.parse::<f64>()
                        && value.is_finite()
                    {
                        let _ = write!(self.code, "{value} @{word} ");
                    }
                }
                _ => {}
            }
        }
        self.code.extend_from_slice(b"@setspecial\n");
        self.code.extend_from_slice(hlx_ps::program_part(file));
        self.add("\n@endspecial");
    }

    /// Adds a file in the middle of other code.
    pub(crate) fn file(&mut self, file: &[u8], at: (i64, i64)) {
        self.end_run(at);
        self.code.extend_from_slice(hlx_ps::program_part(file));
        self.code.extend_from_slice(PART_END);
    }

    fn add(&mut self, code: &str) {
        self.code.extend_from_slice(code.as_bytes());
        self.code.extend_from_slice(PART_END);
    }

    /// Returns the program. `files` are those that it always needs, by name.
    pub(crate) fn finish(
        &mut self,
        prologue: &Prologue,
        size: Size,
        at: (i64, i64),
        color: Color,
        load: &mut dyn FnMut(&str) -> Option<Arc<[u8]>>,
    ) -> Option<Vec<u8>> {
        self.end_run(at);
        let mut program = Vec::new();
        program.extend_from_slice(&load("tex.pro")?);
        for file in &prologue.files {
            program.extend_from_slice(PART_END);
            program.extend_from_slice(file);
        }
        for name in ["texps.pro", "special.pro", "color.pro"] {
            program.extend_from_slice(PART_END);
            program.extend_from_slice(&load(name)?);
        }
        program.extend_from_slice(PART_END);
        let mut setup = format!(
            "TeXDict begin {:.0} {:.0} {} {RESOLUTION} {RESOLUTION} (hlx) @start end\n",
            size.width * SP_PER_BP,
            size.height * SP_PER_BP,
            self.magnification,
        );
        let end = String::from_utf8_lossy(PART_END);
        for literal in &prologue.literals {
            let _ = write!(
                setup,
                "TeXDict begin @defspecial {literal}\n@fedspecial end{end}"
            );
        }
        setup.push_str("TeXDict begin 1 0 bop ");
        for font in 0..self.fonts.glyphs.len() {
            let _ = writeln!(setup, "/hlx@F{font} {font} hlx@font def");
        }
        setup.push_str(&color_command(color));
        setup.push_str(&end);
        program.extend_from_slice(setup.as_bytes());
        program.extend_from_slice(&self.code);
        program.extend_from_slice(PART_END);
        program.extend_from_slice(b"eop end\n");
        Some(program)
    }

    pub(crate) fn fonts<'a>(&'a self, other: &'a dyn FontSource) -> ProgramFonts<'a> {
        ProgramFonts {
            glyphs: &self.fonts.glyphs,
            other,
        }
    }
}

pub(crate) struct ProgramFonts<'a> {
    glyphs: &'a [Vec<(Arc<OutlineFont>, u32, String)>],
    other: &'a dyn FontSource,
}

impl FontSource for ProgramFonts<'_> {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        self.other.load(name)
    }

    fn page_glyph(&self, font: usize, code: u8) -> Option<PageGlyph> {
        let (face, glyph, text) = self.glyphs.get(font)?.get(usize::from(code))?;
        Some(PageGlyph {
            font: face.file(),
            glyph: u16::try_from(*glyph).ok()?,
            text: text.clone(),
        })
    }
}

fn color_command(color: Color) -> String {
    // PDF has short names for the same.
    let operator = color_operator(color, false);
    let (parts, name) = operator.trim_end().rsplit_once(' ').unwrap_or_default();
    let name = match name {
        "g" => "setgray",
        "rg" => "setrgbcolor",
        _ => "setcmykcolor",
    };
    format!("{parts} {name}\n")
}

/// Turns a matrix from the program into one that maps the page as TeX sees it to where the program
/// has put that. Returns `None` if both are the same.
pub(crate) fn change_of(matrix: Matrix, height: f64) -> Option<Matrix> {
    // How a page begins: one inch from the left and the top, with dots as units.
    let dots = RESOLUTION / 72.0;
    let to_dots = [dots, 0.0, 0.0, -dots, -RESOLUTION, dots * (height - 72.0)];
    let change = product(to_dots, matrix);
    let same = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let tolerance = [1e-5, 1e-5, 1e-5, 1e-5, 0.01, 0.01];
    let is_same = change
        .iter()
        .zip(same)
        .zip(tolerance)
        .all(|((a, b), tolerance)| (a - b).abs() < tolerance);
    (!is_same).then_some(change)
}

/// The matrix with which a page begins.
pub(crate) fn unchanged(height: f64) -> Matrix {
    let points = 72.0 / RESOLUTION;
    [points, 0.0, 0.0, -points, 72.0, height - 72.0]
}

fn map([a, b, c, d, e, f]: Matrix, x: f64, y: f64) -> (f64, f64) {
    (a * x + c * y + e, b * x + d * y + f)
}

/// What a page says to the PDF writer, in terms of PDF.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Mark {
    /// Left, bottom, right and top on the page, and the dictionary.
    Annotation([f64; 4], String),
    /// Name, and height above the bottom of the page.
    Destination(String, f64),
    /// Arguments as in `pdf:outline`.
    Bookmark(String),
    /// The name of an object, such as `catalog`, and what to put into it.
    Entries(&'static str, Entries),
}

/// Numbers of bookmarks that are still to come below each open one.
#[derive(Debug, Clone, Default)]
pub(crate) struct OpenBookmarks(Vec<i64>);

impl OpenBookmarks {
    /// The level of the next bookmark, which has `count` others below it.
    fn next(&mut self, count: i64) -> usize {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        if let Some(left) = self.0.last_mut() {
            *left -= 1;
        }
        let level = self.0.len() + 1;
        self.0.push(count.saturating_abs());
        level
    }
}

/// Understands a `pdfmark`, or returns `None` if it has nothing for the page.
pub(crate) fn read_note(note: &Note, height: f64, open: &mut OpenBookmarks) -> Option<Mark> {
    let find = |name: &str| {
        let entry = note.entries.iter().find(|(key, _)| key == name);
        entry.map(|(_, value)| value.trim())
    };
    let destination = |value: &str| {
        // `(name) cvn` gives a name where PDF files have strings.
        let name = value.strip_prefix('/').map(unescape_name);
        name.map_or_else(|| value.to_owned(), |name| literal(&name))
    };
    match note.kind.as_str() {
        "ANN" | "LNK" => {
            let rect = find("Rect")?.trim_matches(['[', ']']);
            let numbers: Vec<f64> = rect
                .split_ascii_whitespace()
                .filter_map(|word| word.parse().ok())
                .collect();
            let [x0, y0, x1, y1] = *numbers.first_chunk::<4>()?;
            let corners = [(x0, y0), (x0, y1), (x1, y0), (x1, y1)];
            let corners = corners.map(|(x, y)| map(note.matrix, x, y));
            let area = corners.iter().fold(
                [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
                |[l, b, r, t], &(x, y)| [l.min(x), b.min(y), r.max(x), t.max(y)],
            );
            let mut dictionary = String::from("<<");
            for (key, value) in &note.entries {
                let _ = match key.as_str() {
                    "Rect" | "" => Ok(()),
                    "Color" => write!(dictionary, "/C {value}"),
                    "Dest" => write!(dictionary, "/Dest {}", destination(value.trim())),
                    "Action" => write!(dictionary, "/A {}", action(value.trim(), note)),
                    _ => write!(dictionary, "/{key} {value}"),
                };
            }
            dictionary.push_str(">>");
            Some(Mark::Annotation(area, dictionary))
        }
        "DEST" => {
            let name = find("Dest")?;
            let name = match name.strip_prefix('/') {
                Some(name) => unescape_name(name),
                None => parse_entries(&format!("<</D {name}>>")).and_then(|entries| {
                    crate::specials::string_value(
                        &format!("<</D {}>>", find_entry(&entries, "D")?),
                        "D",
                    )
                })?,
            };
            let view = find("View").unwrap_or_default().trim_matches(['[', ']']);
            let words: Vec<&str> = view.split_ascii_whitespace().collect();
            let top = match *words.as_slice() {
                ["/XYZ", x, y, ..] => {
                    let x = x.parse().unwrap_or(0.0);
                    y.parse().ok().map(|y| map(note.matrix, x, y).1)
                }
                ["/FitH" | "/FitBH", y, ..] => y.parse().ok().map(|y| map(note.matrix, 0.0, y).1),
                _ => None,
            };
            Some(Mark::Destination(name, top.unwrap_or(height)))
        }
        "OUT" => {
            let count = find("Count").and_then(|count| count.parse::<i64>().ok());
            let count = count.unwrap_or(0);
            let level = open.next(count);
            let state = if count < 0 { "[-]" } else { "[]" };
            let mut bookmark = format!("{state} {level} <<");
            for (key, value) in &note.entries {
                let _ = match key.as_str() {
                    "Count" | "" => Ok(()),
                    "Dest" => write!(bookmark, "/Dest {}", destination(value.trim())),
                    "Action" => write!(bookmark, "/A {}", action(value.trim(), note)),
                    _ => write!(bookmark, "/{key} {value}"),
                };
            }
            bookmark.push_str(">>");
            Some(Mark::Bookmark(bookmark))
        }
        "DOCINFO" => Some(Mark::Entries("docinfo", note.entries.clone())),
        "PAGE" => Some(Mark::Entries("thispage", note.entries.clone())),
        "DOCVIEW" => Some(Mark::Entries("catalog", note.entries.clone())),
        "PUT" => {
            let (_, target) = note.entries.first()?;
            let (_, value) = note.entries.get(1)?;
            let name = match target.trim() {
                "{Catalog}" => "catalog",
                "{ThisPage}" => "thispage",
                _ => return None,
            };
            Some(Mark::Entries(name, parse_entries(value)?))
        }
        _ => None,
    }
}

/// `pdfmark` calls the kind of an action its `/Subtype`, or has only that.
fn action(value: &str, note: &Note) -> String {
    if value.starts_with("<<") {
        return value.replace("/Subtype", "/S");
    }
    let mut text = format!("<</S {value}");
    for (from, to) in [("File", "F"), ("URI", "URI")] {
        if let Some((_, value)) = note.entries.iter().find(|(key, _)| key == from) {
            let _ = write!(text, "/{to} {value}");
        }
    }
    text.push_str(">>");
    text
}

fn literal(text: &str) -> String {
    let mut literal = String::from("(");
    for char in text.chars() {
        if matches!(char, '(' | ')' | '\\') {
            literal.push('\\');
        }
        literal.push(char);
    }
    literal.push(')');
    literal
}

/// Undoes the `#xx` in a name of a PDF file.
fn unescape_name(name: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = name.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let code = after
            .get(..2)
            .filter(|_| byte == b'#')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        if let Some(code) = code {
            bytes.push(code);
            rest = &after[2..];
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(kind: &str, entries: &[(&str, &str)]) -> Note {
        let entries = entries.iter();
        Note {
            kind: kind.to_owned(),
            entries: entries
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            // As TeX sees the page, with y downwards.
            matrix: [1.0, 0.0, 0.0, -1.0, 72.0, 700.0],
            point: None,
        }
    }

    #[test]
    fn only_real_postscript_needs_a_program() {
        let needs = |specials: &[&str]| {
            let specials: Vec<_> = specials.iter().map(|s| s.as_bytes().to_vec()).collect();
            let mut prologue = Prologue::default();
            let problems = prologue.read(&specials, &mut |name| {
                (name == "a.pro").then(|| Arc::from(&b"/bop-hook {} def"[..]))
            });
            (prologue.needs_program(&specials), problems)
        };
        assert!(!needs(&["header=b.pro", "papersize=1in,2in", "PSfile=a.eps"]).0);
        assert_eq!(
            needs(&["header=b.pro"]).1,
            ["the PostScript header `b.pro` is missing"]
        );
        assert!(!needs(&["ps: currentpoint grestore moveto", "color push gray 1"]).0);
        assert!(needs(&["ps: gsave 1 0 0 setrgbcolor"]).0);
        assert!(needs(&["\"newpath"]).0);
        assert!(needs(&["pn 8"]).0);
        // Hooks run on each page.
        assert!(needs(&["header={a.pro} pre={x}"]).0);
        assert!(needs(&["! userdict begin /eop-hook { } def end"]).0);
    }

    #[test]
    fn a_page_that_code_leaves_alone_has_no_change() {
        assert_eq!(change_of(unchanged(800.0), 800.0), None);
        let mut moved = unchanged(800.0);
        moved[4] += 10.0;
        let change = change_of(moved, 800.0).unwrap();
        assert!((change[4] - 10.0).abs() < 1e-6, "{change:?}");
        assert!((change[0] - 1.0).abs() < 1e-9, "{change:?}");
    }

    #[test]
    fn links_and_their_targets_are_read() {
        let mut open = OpenBookmarks::default();
        let entries = [
            ("Rect", "[10 20 30 5 ]"),
            ("Dest", "/a#28b "),
            ("Color", "[1 0 0 ]"),
        ];
        let link = read_note(&note("ANN", &entries), 800.0, &mut open).unwrap();
        let Mark::Annotation(area, dictionary) = link else {
            panic!("{link:?}");
        };
        assert_eq!(area, [82.0, 680.0, 102.0, 695.0]);
        assert!(dictionary.contains("/Dest (a\\(b)"), "{dictionary}");
        assert!(dictionary.contains("/C [1 0 0 ]"), "{dictionary}");
        let entries = [("View", "[/XYZ 5 100 null ]"), ("Dest", "/x ")];
        assert_eq!(
            read_note(&note("DEST", &entries), 800.0, &mut open),
            Some(Mark::Destination("x".to_owned(), 600.0))
        );
    }

    #[test]
    fn counts_of_bookmarks_become_levels() {
        let mut open = OpenBookmarks::default();
        let mut level = |count: &str| {
            let entries = [("Count", count), ("Title", "(t)")];
            let entries = if count.is_empty() {
                &entries[1..]
            } else {
                &entries
            };
            match read_note(&note("OUT", entries), 800.0, &mut open) {
                Some(Mark::Bookmark(text)) => text.split(' ').nth(1).unwrap().to_owned(),
                other => panic!("{other:?}"),
            }
        };
        let levels = ["2", "-1", "", "", "", "1", ""].map(&mut level);
        assert_eq!(levels, ["1", "2", "3", "2", "1", "1", "2"]);
    }
}
