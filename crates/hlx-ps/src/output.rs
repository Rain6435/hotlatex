//! Writes what a figure draws as a PDF file.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

use crate::budget::{Charge, work};
use crate::graphics::{Clip, Color, GState, Paint, Segment};
use crate::matrix::{Matrix, Point};
use crate::object::{Res, Signal};

/// Bytes of the page's content and of all other objects.
const MAX_OUTPUT: usize = 256 << 20;

/// A glyph, with its outline in thousandths of the font size.
#[derive(Debug)]
pub(crate) struct Glyph {
    pub(crate) path: Vec<Segment>,
    /// Advance in the same unit.
    pub(crate) width: Point,
    pub(crate) text: String,
    pub(crate) _charge: Charge,
}

/// Glyphs of one font of the output, which has up to 256 of them.
#[derive(Default)]
struct Font {
    glyphs: Vec<Rc<Glyph>>,
}

/// Characters that are shown but not written yet.
struct Run {
    font: usize,
    matrix: Matrix,
    codes: Vec<u8>,
    /// Where the next character has to be to belong to the run.
    end: Point,
}

/// The part of the graphics state that the content has set.
#[derive(Clone, Default)]
struct Written {
    clip: Option<Rc<Clip>>,
    fill: Option<Paint>,
    stroke: Option<Paint>,
    line: Option<Line>,
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    width: f64,
    cap: i64,
    join: i64,
    miter: f64,
    dash: Vec<f64>,
    phase: f64,
}

/// Content that is written aside, for a pattern.
pub(crate) struct Aside {
    content: String,
    written: Written,
}

/// Part of what a page shows.
pub(crate) enum Drawing {
    /// Content that needs no resources.
    Operators(String),
    File(Vec<u8>),
}

pub(crate) struct Output {
    content: String,
    written: Written,
    run: Option<Run>,
    fonts: Vec<Font>,
    /// Font and code of each glyph, by its address. The fonts keep the glyphs alive.
    codes: HashMap<*const Glyph, (usize, u8)>,
    objects: Vec<Vec<u8>>,
    /// Sizes of `objects` and what is done of the content.
    size: usize,
    images: Vec<usize>,
    /// Images that were drawn before, by their bytes.
    known_images: HashMap<Vec<u8>, usize>,
    patterns: Vec<usize>,
    shadings: Vec<usize>,
    /// Whether anything was painted.
    pub(crate) has_marks: bool,
}

/// Catalog, pages, page, content and resources come first.
const FIRST_OBJECT: usize = 6;

impl Output {
    pub(crate) fn new() -> Self {
        Self {
            content: String::new(),
            written: Written::default(),
            run: None,
            fonts: Vec::new(),
            codes: HashMap::new(),
            objects: Vec::new(),
            size: 0,
            images: Vec::new(),
            known_images: HashMap::new(),
            patterns: Vec::new(),
            shadings: Vec::new(),
            has_marks: false,
        }
    }

    pub(crate) fn check_size(&self) -> Res {
        if self.size + self.content.len() > MAX_OUTPUT {
            return Err(Signal::Limit);
        }
        Ok(())
    }

    /// Adds an object and returns its number.
    pub(crate) fn add_object(&mut self, body: Vec<u8>) -> Res<usize> {
        let number = self.put_object(body);
        self.check_size()?;
        Ok(number)
    }

    fn put_object(&mut self, body: Vec<u8>) -> usize {
        self.size += body.len();
        self.objects.push(body);
        self.objects.len() - 1 + FIRST_OBJECT
    }

    pub(crate) fn add_stream(&mut self, dictionary: &str, data: &[u8]) -> Res<usize> {
        self.add_object(packed_stream(dictionary, data))
    }

    // ----- State ----------------------------------------------------------------------------

    fn set_clip(&mut self, clip: Option<&Rc<Clip>>) -> Res {
        let same = |a: Option<&Rc<Clip>>, b: Option<&Rc<Clip>>| match (a, b) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same(self.written.clip.as_ref(), clip) {
            return Ok(());
        }
        self.end_run();
        let depth = self.written.clip.as_ref().map_or(0, |clip| clip.depth);
        // The clips inside the written one, the last one first.
        let mut new = Vec::new();
        let mut rest = clip;
        while let Some(clip) = rest.filter(|clip| clip.depth > depth) {
            new.push(clip);
            rest = clip.outer.as_ref();
        }
        if !same(self.written.clip.as_ref(), rest) {
            // PDF can only go back to a saved state.
            if self.written.clip.is_some() {
                self.content.push_str("Q\n");
            }
            self.written = Written::default();
            while let Some(clip) = rest {
                new.push(clip);
                rest = clip.outer.as_ref();
            }
        }
        if self.written.clip.is_none() && !new.is_empty() {
            self.content.push_str("q\n");
        }
        for clip in new.into_iter().rev() {
            write_clip(&mut self.content, clip);
            self.check_size()?;
        }
        self.written.clip = clip.cloned();
        Ok(())
    }

    fn set_fill(&mut self, paint: &Paint) {
        if self.written.fill.as_ref() != Some(paint) {
            self.end_run();
            write_paint(&mut self.content, paint, false);
            self.written.fill = Some(paint.clone());
        }
    }

    fn begin_path(&mut self, state: &GState) -> Res {
        self.end_run();
        self.check_size()?;
        self.has_marks = true;
        self.set_clip(state.clip.as_ref())
    }

    pub(crate) fn fill(&mut self, state: &GState, even_odd: bool) -> Res {
        if state
            .path
            .iter()
            .all(|part| matches!(part, Segment::Move(_)))
        {
            return Ok(());
        }
        self.begin_path(state)?;
        self.set_fill(&state.final_paint());
        write_path(&mut self.content, &state.path, Matrix::IDENTITY);
        self.content.push_str(if even_odd { "f*\n" } else { "f\n" });
        Ok(())
    }

    pub(crate) fn stroke(&mut self, state: &GState) -> Res {
        if state
            .path
            .iter()
            .all(|part| matches!(part, Segment::Move(_)))
        {
            return Ok(());
        }
        let scale = state.ctm.uniform_scale();
        let inverse = state.ctm.inverse();
        // Without area, the pen has no size. The thinnest line shows most of it.
        let (scale, matrix) = match (scale, inverse) {
            (Some(scale), _) => (scale, None),
            (None, Some(inverse)) => (1.0, Some(inverse)),
            (None, None) => (0.0, None),
        };
        self.begin_path(state)?;
        let paint = state.final_paint();
        if self.written.stroke.as_ref() != Some(&paint) {
            write_paint(&mut self.content, &paint, true);
            self.written.stroke = Some(paint);
        }
        let line = Line {
            width: state.line_width * scale,
            cap: state.cap,
            join: state.join,
            miter: state.miter,
            dash: state.dash.iter().map(|length| length * scale).collect(),
            phase: state.dash_phase * scale,
        };
        if self.written.line.as_ref() != Some(&line) {
            self.write_line(&line);
        }
        if let Some(inverse) = matrix {
            self.content.push_str("q\n");
            write_matrix(&mut self.content, state.ctm);
            self.content.push_str("cm\n");
            write_path(&mut self.content, &state.path, inverse);
            self.content.push_str("S\nQ\n");
        } else {
            write_path(&mut self.content, &state.path, Matrix::IDENTITY);
            self.content.push_str("S\n");
        }
        Ok(())
    }

    fn write_line(&mut self, line: &Line) {
        let old = self.written.line.replace(line.clone());
        let content = &mut self.content;
        let is_new =
            |same: fn(&Line, &Line) -> bool| old.as_ref().is_none_or(|old| !same(old, line));
        if is_new(|a, b| a.width == b.width) {
            write_precise(content, line.width);
            content.push_str("w\n");
        }
        if is_new(|a, b| a.cap == b.cap) {
            let _ = writeln!(content, "{} J", line.cap);
        }
        if is_new(|a, b| a.join == b.join) {
            let _ = writeln!(content, "{} j", line.join);
        }
        if is_new(|a, b| a.miter == b.miter) {
            write_number(content, line.miter.max(1.0));
            content.push_str("M\n");
        }
        if is_new(|a, b| a.dash == b.dash && a.phase == b.phase) {
            content.push('[');
            for length in &line.dash {
                write_precise(content, *length);
            }
            content.push_str("] ");
            write_precise(content, line.phase);
            content.push_str("d\n");
        }
    }

    // ----- Text -----------------------------------------------------------------------------

    /// Shows a glyph. `matrix` maps thousandths of the font size to the page.
    pub(crate) fn show(&mut self, state: &GState, glyph: &Rc<Glyph>, matrix: Matrix) -> Res {
        self.has_marks = true;
        let (font, code) = self.code_of(glyph);
        self.set_clip(state.clip.as_ref())?;
        self.set_fill(&state.final_paint());
        let [a, b, c, d, x, y] = matrix.0;
        let joins = |run: &Run| {
            let is_near = |a: f64, b: f64| (a - b).abs() < 0.005;
            run.font == font
                && run.matrix.0[..4] == [a, b, c, d]
                && is_near(run.end.x, x)
                && is_near(run.end.y, y)
        };
        if !self.run.as_ref().is_some_and(joins) {
            self.end_run();
            self.check_size()?;
        }
        let end = matrix.apply(glyph.width.x.round(), 0.0);
        let run = self.run.get_or_insert_with(|| Run {
            font,
            matrix,
            codes: Vec::new(),
            end,
        });
        run.codes.push(code);
        run.end = end;
        Ok(())
    }

    fn code_of(&mut self, glyph: &Rc<Glyph>) -> (usize, u8) {
        if let Some(known) = self.codes.get(&Rc::as_ptr(glyph)) {
            return *known;
        }
        if self
            .fonts
            .last()
            .is_none_or(|font| font.glyphs.len() >= 256)
        {
            self.fonts.push(Font::default());
        }
        let font = self.fonts.len() - 1;
        let glyphs = &mut self.fonts[font].glyphs;
        let code = glyphs.len() as u8;
        glyphs.push(Rc::clone(glyph));
        self.codes.insert(Rc::as_ptr(glyph), (font, code));
        (font, code)
    }

    fn end_run(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        let _ = write!(self.content, "BT /F{} 1 Tf ", run.font);
        // The glyphs have a unit of one thousandth.
        let [a, b, c, d, x, y] = run.matrix.0;
        let matrix = Matrix([a * 1e3, b * 1e3, c * 1e3, d * 1e3, x, y]);
        write_matrix(&mut self.content, matrix);
        self.content.push_str("Tm <");
        for code in run.codes {
            let _ = write!(self.content, "{code:02x}");
        }
        self.content.push_str("> Tj ET\n");
    }

    // ----- Images, patterns and shadings ----------------------------------------------------

    /// Draws an image XObject into the unit square of `matrix`.
    pub(crate) fn image(&mut self, state: &GState, stream: Vec<u8>, matrix: Matrix) -> Res {
        self.begin_path(state)?;
        self.set_fill(&state.final_paint());
        let index = match self.known_images.get(&stream) {
            Some(index) => *index,
            None => {
                let number = self.add_object(stream.clone())?;
                self.images.push(number);
                let index = self.images.len() - 1;
                // Bitmap fonts repeat small images.
                if stream.len() < 4096 {
                    self.known_images.insert(stream, index);
                }
                index
            }
        };
        self.content.push_str("q\n");
        write_matrix(&mut self.content, matrix);
        let _ = writeln!(self.content, "cm /I{index} Do Q");
        Ok(())
    }

    pub(crate) fn shade(&mut self, state: &GState, shading: usize) -> Res {
        self.begin_path(state)?;
        self.shadings.push(shading);
        self.content.push_str("q\n");
        write_matrix(&mut self.content, state.ctm);
        let _ = writeln!(self.content, "cm /S{} sh Q", self.shadings.len() - 1);
        Ok(())
    }

    /// Adds a pattern, which the page can use as [`Paint::Pattern`].
    pub(crate) fn add_pattern(&mut self, object: usize) -> usize {
        self.patterns.push(object);
        self.patterns.len() - 1
    }

    /// Lets what follows go to the content of a pattern.
    pub(crate) fn begin_aside(&mut self) -> Aside {
        self.end_run();
        Aside {
            content: std::mem::take(&mut self.content),
            written: std::mem::take(&mut self.written),
        }
    }

    /// Returns the content since [`Self::begin_aside`].
    pub(crate) fn end_aside(&mut self, aside: Aside) -> String {
        self.finish_content();
        let content = std::mem::replace(&mut self.content, aside.content);
        self.written = aside.written;
        content
    }

    fn finish_content(&mut self) {
        self.end_run();
        if self.written.clip.is_some() {
            self.content.push_str("Q\n");
        }
        self.written = Written::default();
    }

    // ----- File -----------------------------------------------------------------------------

    /// Returns what was drawn since the last call, on a page that shows `area`.
    pub(crate) fn take_drawing(&mut self, area: [f64; 4]) -> Option<Drawing> {
        self.finish_content();
        let content = std::mem::take(&mut self.content);
        if !std::mem::take(&mut self.has_marks) {
            return None;
        }
        self.size += content.len();
        // Only the names of resources have slashes.
        if !content.contains('/') {
            return Some(Drawing::Operators(content));
        }
        let end = self.objects.len();
        let pdf = self.file(&content, area, true);
        // The next part has its own copy of the fonts.
        self.objects.truncate(end);
        self.size += pdf.len();
        Some(Drawing::File(pdf))
    }

    /// Counts what is kept elsewhere.
    pub(crate) fn count(&mut self, bytes: usize) {
        self.size += bytes;
    }

    /// Returns the file with one page that shows `area`: left, bottom, right and top.
    pub(crate) fn finish(mut self, area: [f64; 4]) -> Vec<u8> {
        self.finish_content();
        let content = std::mem::take(&mut self.content);
        self.file(&content, area, false)
    }

    /// Returns a file with `content`, and without the objects that it does not need if `is_part`.
    fn file(&mut self, content: &str, area: [f64; 4], is_part: bool) -> Vec<u8> {
        let names: HashSet<&str> = content
            .split_ascii_whitespace()
            .filter(|word| word.starts_with('/'))
            .collect();
        // Patterns have the resources of the page.
        let needs_all = !is_part || names.contains("/Pattern");
        let is_needed =
            |prefix: &str, index: usize| needs_all || names.contains(&*format!("/{prefix}{index}"));
        let fonts = std::mem::take(&mut self.fonts);
        let numbers: Vec<usize> = fonts
            .iter()
            .enumerate()
            .map(|(index, font)| {
                if is_needed("F", index) {
                    self.add_font(font)
                } else {
                    0
                }
            })
            .collect();
        self.fonts = fonts;
        let fonts = numbers;
        let mut resources = String::from("<<");
        let tables = [
            ("Font", "F", &fonts),
            ("XObject", "I", &self.images),
            ("Pattern", "P", &self.patterns),
            ("Shading", "S", &self.shadings),
        ];
        for (table, prefix, numbers) in tables {
            if numbers.is_empty() {
                continue;
            }
            let _ = write!(resources, "/{table}<<");
            for (index, number) in numbers.iter().enumerate() {
                if is_needed(prefix, index) {
                    let _ = write!(resources, "/{prefix}{index} {number} 0 R");
                }
            }
            resources.push_str(">>");
        }
        resources.push_str(">>");
        let mut media_box = String::new();
        for value in area {
            write_number(&mut media_box, value);
        }
        let page = format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[{}]/Contents 4 0 R/Resources 5 0 R>>",
            media_box.trim_end()
        );
        let first = [
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
            page.into_bytes(),
            packed_stream("", content.as_bytes()),
            resources.into_bytes(),
        ];
        let mut file = b"%PDF-1.5\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let bodies: Vec<&Vec<u8>> = first.iter().chain(&self.objects).collect();
        let used = is_part.then(|| reachable(&bodies));
        let mut offsets = Vec::new();
        for (index, body) in bodies.into_iter().enumerate() {
            if used.as_ref().is_some_and(|used| !used.contains(&index)) {
                offsets.push(0);
                continue;
            }
            offsets.push(file.len());
            file.extend(format!("{} 0 obj\n", index + 1).bytes());
            file.extend(body);
            file.extend(b"\nendobj\n");
        }
        let start = file.len();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for offset in &offsets {
            if *offset == 0 {
                table.push_str("0000000000 00000 f \n");
            } else {
                let _ = writeln!(table, "{offset:010} 00000 n ");
            }
        }
        let _ = write!(
            table,
            "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n",
            offsets.len() + 1
        );
        file.extend(table.bytes());
        file
    }

    /// Adds a Type 3 font. Its glyphs are paths, whatever kind of font they are from.
    fn add_font(&mut self, font: &Font) -> usize {
        let mut procedures = String::new();
        let mut names = String::new();
        let mut widths = String::new();
        let mut texts = String::new();
        let mut area = [0.0f64; 4];
        for (code, glyph) in font.glyphs.iter().enumerate() {
            let bounds = crate::graphics::bounds(&glyph.path).unwrap_or_default();
            area = [
                area[0].min(bounds[0]),
                area[1].min(bounds[1]),
                area[2].max(bounds[2]),
                area[3].max(bounds[3]),
            ];
            let width = glyph.width.x.round();
            let mut content = String::new();
            write_number(&mut content, width);
            content.push_str("0 ");
            for value in bounds {
                write_number(&mut content, value);
            }
            content.push_str("d1\n");
            write_path(&mut content, &glyph.path, Matrix::IDENTITY);
            content.push_str("f\n");
            let number = self.put_object(packed_stream("", content.as_bytes()));
            let _ = write!(procedures, "/g{code} {number} 0 R");
            let _ = write!(names, "/g{code}");
            write_number(&mut widths, width);
            if !glyph.text.is_empty() {
                let _ = write!(texts, "<{code:02x}> <");
                for unit in glyph.text.encode_utf16() {
                    let _ = write!(texts, "{unit:04x}");
                }
                texts.push_str(">\n");
            }
        }
        let count = texts.lines().count();
        let mut map = String::from(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
             /CMapName /T def /CMapType 2 def\n\
             1 begincodespacerange <00> <ff> endcodespacerange\n",
        );
        let lines: Vec<&str> = texts.lines().collect();
        for lines in lines.chunks(100) {
            let _ = writeln!(
                map,
                "{} beginbfchar\n{}\nendbfchar",
                lines.len(),
                lines.join("\n")
            );
        }
        map.push_str("endcmap end end\n");
        let map = if count > 0 {
            let map = self.put_object(packed_stream("", map.as_bytes()));
            format!("/ToUnicode {map} 0 R")
        } else {
            String::new()
        };
        let mut bounds = String::new();
        for value in area {
            write_number(&mut bounds, value);
        }
        self.put_object(
            format!(
                "<</Type/Font/Subtype/Type3/FontMatrix[.001 0 0 .001 0 0]/FontBBox[{}]\
                 /FirstChar 0/LastChar {}/Widths[{}]/Encoding<</Type/Encoding/Differences[0{names}]>>\
                 /CharProcs<<{procedures}>>/Resources<<>>{map}>>",
                bounds.trim_end(),
                font.glyphs.len().saturating_sub(1),
                widths.trim_end(),
            )
            .into_bytes(),
        )
    }
}

/// Indexes of the objects that the first one refers to, also through others.
fn reachable(bodies: &[&Vec<u8>]) -> HashSet<usize> {
    let mut found = HashSet::from([0]);
    let mut open = vec![0];
    while let Some(index) = open.pop() {
        let Some(body) = bodies.get(index) else {
            continue;
        };
        let end = body.windows(6).position(|part| part == b"stream");
        let dictionary = body.get(..end.unwrap_or(body.len())).unwrap_or_default();
        let dictionary = String::from_utf8_lossy(dictionary);
        for (at, _) in dictionary.match_indices(" 0 R") {
            let digits = dictionary[..at]
                .rsplit(|c: char| !c.is_ascii_digit())
                .next();
            let number = digits.and_then(|digits| digits.parse::<usize>().ok());
            if let Some(index) = number.and_then(|number| number.checked_sub(1))
                && found.insert(index)
            {
                open.push(index);
            }
        }
    }
    found
}

/// Operators that make the clips apply together.
pub(crate) fn write_clips(clip: Option<&Rc<Clip>>) -> String {
    let mut clips = Vec::new();
    let mut rest = clip;
    while let Some(clip) = rest {
        clips.push(clip);
        rest = clip.outer.as_ref();
    }
    let mut content = String::new();
    for clip in clips.into_iter().rev() {
        write_clip(&mut content, clip);
    }
    content
}

fn write_clip(content: &mut String, clip: &Clip) {
    if clip.path.is_empty() {
        content.push_str("0 0 m\n");
    }
    write_path(content, &clip.path, Matrix::IDENTITY);
    content.push_str(if clip.even_odd { "W* n\n" } else { "W n\n" });
}

/// A stream object, compressed if that helps.
pub(crate) fn packed_stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    work(data.len() / 8);
    if data.len() > 64 {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        if packed.len() + 20 < data.len() {
            return stream(&format!("{dictionary}/Filter/FlateDecode"), &packed);
        }
    }
    stream(dictionary, data)
}

pub(crate) fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!("<<{dictionary}/Length {}>>stream\n", data.len()).into_bytes();
    object.extend(data);
    object.extend(b"\nendstream");
    object
}

pub(crate) fn write_paint(content: &mut String, paint: &Paint, is_stroke: bool) {
    let operator = match paint {
        Paint::Color(Color::Gray(level)) => {
            write_number(content, *level);
            ["g", "G"]
        }
        Paint::Color(Color::Rgb(parts)) => {
            parts.iter().for_each(|part| write_number(content, *part));
            ["rg", "RG"]
        }
        Paint::Color(Color::Cmyk(parts)) => {
            parts.iter().for_each(|part| write_number(content, *part));
            ["k", "K"]
        }
        Paint::Pattern(index) => {
            let space = if is_stroke { "CS" } else { "cs" };
            let _ = write!(content, "/Pattern {space} /P{index} ");
            ["scn", "SCN"]
        }
    };
    content.push_str(operator[usize::from(is_stroke)]);
    content.push('\n');
}

fn write_path(content: &mut String, path: &[Segment], matrix: Matrix) {
    work(path.len() / 4);
    // Something scales what is not in points, and with it the lost digits.
    let digits = if matrix == Matrix::IDENTITY { 3 } else { 7 };
    let write = |content: &mut String, point: &Point| {
        let point = matrix.apply(point.x, point.y);
        write_digits(content, point.x, digits);
        write_digits(content, point.y, digits);
    };
    for segment in path {
        match segment {
            Segment::Move(point) => {
                write(content, point);
                content.push_str("m\n");
            }
            Segment::Line(point) => {
                write(content, point);
                content.push_str("l\n");
            }
            Segment::Curve(a, b, c) => {
                [a, b, c]
                    .into_iter()
                    .for_each(|point| write(content, point));
                content.push_str("c\n");
            }
            Segment::Close => content.push_str("h\n"),
        }
    }
}

pub(crate) fn write_matrix(content: &mut String, matrix: Matrix) {
    for value in matrix.0 {
        write_precise(content, value);
    }
}

/// Writes a number with up to three digits after the point, and a space.
pub(crate) fn write_number(content: &mut String, value: f64) {
    write_digits(content, value, 3);
}

fn write_precise(content: &mut String, value: f64) {
    write_digits(content, value, 7);
}

fn write_digits(content: &mut String, value: f64, digits: usize) {
    let value = if value.is_finite() { value } else { 0.0 };
    if value == value.trunc() && value.abs() < 1e9 {
        let _ = write!(content, "{} ", value as i64);
        return;
    }
    let start = content.len();
    let _ = write!(content, "{value:.digits$}");
    let written = &content[start..];
    if written.contains('.') {
        let written = written.trim_end_matches('0').trim_end_matches('.');
        let length = written.len();
        content.truncate(start + length);
    }
    if &content[start..] == "-0" {
        content.truncate(start);
        content.push('0');
    }
    content.push(' ');
}
