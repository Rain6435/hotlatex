//! Resolution between the PDF and its source down to a single word or math symbol.
//!
//! The spatial index attributes glyphs to source *lines*. To go further, the characters drawn for
//! a line are aligned with the characters its LaTeX produces, and the clicked glyph is followed to
//! the source character it was matched with, or a cursor position to the glyphs it was matched
//! with. Everything runs on request, so compiles pay nothing for it, and whatever cannot be matched
//! keeps its line-level location.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use hlx_backend::command_rendered_text;
use hlx_scene::{MAX_GROUP_DEPTH, PageScene, Point, Rect, SceneItem, SceneKind, Transform2D};
use hlx_span::{ByteRange, SourceLocation, SpanId, SpanTable};
use hlx_spatial::{DocumentSpatialIndex, SourceHit};

/// Largest alignment table, in cells, computed for one stretch of text.
const MAX_ALIGN_CELLS: usize = 4_000_000;
/// Length of the character sequences that split long texts into separately aligned stretches.
const ANCHOR_LEN: usize = 8;
/// Alignment rounds: the first follows reading order, later ones pick up displaced text such as
/// footnote bodies or a subscript drawn before the superscript written ahead of it.
const MAX_ALIGN_ROUNDS: usize = 3;
/// Shortest displaced fragment trusted wherever it was drawn.
const MIN_DISPLACED_RUN: usize = 3;
/// How far, in characters, a shorter displaced fragment may be from its neighbors' source.
const MAX_DISPLACED_DISTANCE: usize = 12;

/// Source location of a click in the PDF, narrowed to the clicked word or math symbol if possible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceTarget {
    /// Matched location. Its `location` is the start of the selection, and its `pdf_rect` covers
    /// the selected word or symbol on the page.
    pub hit: SourceHit,
    /// End of the selection. Equal to `hit.location` when only the source line is known.
    pub end: SourceLocation,
}

/// Selection found by [`locate`], before conversion to line and column coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LocatedSource {
    pub(crate) span: SpanId,
    pub(crate) range: ByteRange,
    pub(crate) pdf_rect: Rect,
}

/// Finds the source of the glyph closest to `point`, or `None` if only its line is known.
pub(crate) fn locate(
    layout: Layout<'_>,
    page_index: u32,
    point: Point,
    radius_pt: f64,
) -> Option<LocatedSource> {
    let page = layout.pages.get(page_index as usize)?;
    let clicked = nearest_glyph(&page_glyphs(page), point, radius_pt, layout.table)?;
    let span = clicked.span;
    let (range, pdf_rect) = Block::load(layout, block_of(layout.table, span))?
        .alignments(span)
        .find_map(|aligned| aligned.source_of(&clicked, layout.text))?;
    Some(LocatedSource {
        span,
        range,
        pdf_rect,
    })
}

/// Finds where the word, math symbol, or command at `offset` is drawn, as one rectangle per line
/// it occupies. Returns nothing if `offset` touches none that can be traced.
pub(crate) fn locate_drawn(layout: Layout<'_>, offset: usize) -> Vec<(u32, Rect)> {
    let Layout { table, text, .. } = layout;
    // The end of a line belongs to it, although its span stops there.
    let Some(span) = table.enclosing_span(offset).or_else(|| {
        let before = offset.checked_sub(1)?;
        table.enclosing_span(before)
    }) else {
        return Vec::new();
    };
    let own_block = block_of(table, span);
    // `\title` and its like are drawn by `\maketitle`, not where they are written.
    let block = table
        .range(own_block)
        .and_then(|r| text.get(r.to_range()))
        .filter(|t| is_title_command(t))
        .and_then(|_| {
            table.entries().iter().find(|e| {
                e.parent.is_none()
                    && text
                        .get(e.range.to_range())
                        .is_some_and(|t| t.trim_start().starts_with("\\maketitle"))
            })
        })
        .map_or(own_block, |e| e.span_id);
    Block::load(layout, block)
        .and_then(|block| {
            block
                .alignments(span)
                .map(|aligned| aligned.drawn_at(offset, text))
                .find(|areas| !areas.is_empty())
        })
        .unwrap_or_default()
}

/// Compiled pages with the source they were compiled from.
#[derive(Clone, Copy)]
pub(crate) struct Layout<'a> {
    pub(crate) pages: &'a [PageScene],
    pub(crate) index: &'a DocumentSpatialIndex,
    pub(crate) table: &'a SpanTable,
    pub(crate) text: &'a str,
}

/// Source and glyphs of one outermost span.
struct Block<'a> {
    table: &'a SpanTable,
    span: SpanId,
    range: ByteRange,
    source: LexedSource,
    /// Glyphs on every page the block reaches, in drawing order.
    glyphs: Vec<Glyph>,
}

impl<'a> Block<'a> {
    fn load(layout: Layout<'a>, span: SpanId) -> Option<Self> {
        let Layout {
            pages,
            index,
            table,
            text,
        } = layout;
        let range = table.range(span)?;
        let source = match generating_commands(text.get(range.to_range())?) {
            Some(commands) => Lexer::lex_arguments_of(text, commands),
            None => Lexer::lex(text, range),
        };
        let spans: HashSet<SpanId> = table
            .entries()
            .iter()
            .filter(|e| e.range.start >= range.start && e.range.end <= range.end)
            .map(|e| e.span_id)
            .collect();
        let on_pages: BTreeSet<u32> = spans
            .iter()
            .flat_map(|&s| index.pages_for_span(s))
            .copied()
            .collect();
        let glyphs = on_pages
            .into_iter()
            .filter_map(|p| pages.get(p as usize))
            .flat_map(page_glyphs)
            .filter(|g| spans.contains(&g.span))
            .collect();
        Some(Self {
            table,
            span,
            range,
            source,
            glyphs,
        })
    }

    /// Alignments to try for something attributed to `span`, best first.
    ///
    /// The line alone is the strongest evidence. The whole block is used where the recorded line
    /// is off, or the text came from elsewhere, as for `\maketitle`.
    fn alignments(&self, span: SpanId) -> impl Iterator<Item = Aligned> + '_ {
        let line = self.table.range(span).filter(|r| {
            span != self.span && r.start >= self.range.start && r.end <= self.range.end
        });
        let on_line = line.into_iter().map(move |range| {
            let glyphs = self
                .glyphs
                .iter()
                .filter(|g| g.span == span)
                .copied()
                .collect();
            Aligned::new(glyphs, self.source.within(range), range)
        });
        let whole = std::iter::once_with(|| {
            Aligned::new(self.glyphs.clone(), self.source.clone(), self.range)
        });
        on_line.chain(whole)
    }
}

fn is_title_command(block_text: &str) -> bool {
    let trimmed = block_text.trim_start();
    ["\\title", "\\author", "\\date"]
        .iter()
        .any(|command| trimmed.starts_with(command))
}

/// Outermost span enclosing `span`: the paragraph, equation, or environment it belongs to.
pub(crate) fn block_of(table: &SpanTable, span: SpanId) -> SpanId {
    table
        .ancestors(span)
        .ok()
        .and_then(|chain| chain.last().copied())
        .unwrap_or(span)
}

// ---------------------------------------------------------------------------
// Drawn glyphs
// ---------------------------------------------------------------------------

/// Visible glyph in page coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Glyph {
    page_index: u32,
    span: SpanId,
    rect: Rect,
    baseline_y: f64,
    size: f64,
    chars: Folded,
}

impl Glyph {
    fn is_on_line_of(&self, other: &Self) -> bool {
        self.page_index == other.page_index
            && (self.baseline_y - other.baseline_y).abs() <= 0.5 * other.size
    }
}

fn page_glyphs(page: &PageScene) -> Vec<Glyph> {
    let mut out = Vec::new();
    for item in &page.items {
        collect_glyphs(item, Transform2D::IDENTITY, page.page_index, 0, &mut out);
    }
    out
}

fn collect_glyphs(
    item: &SceneItem,
    transform: Transform2D,
    page_index: u32,
    depth: usize,
    out: &mut Vec<Glyph>,
) {
    match &item.kind {
        SceneKind::Group(group) if depth < MAX_GROUP_DEPTH => {
            let child_transform = transform.multiply(&group.transform);
            for child in &group.children {
                collect_glyphs(child, child_transform, page_index, depth + 1, out);
            }
        }
        SceneKind::GlyphRun(run) if !item.span.is_detached() => {
            let mut x = run.origin.x;
            for glyph in &run.glyphs {
                let advance = f64::from(glyph.x_advance);
                let chars = Folded::from_text(&glyph.unicode_cluster);
                if !chars.as_slice().is_empty() {
                    let local = Rect {
                        x: x + f64::from(glyph.x_offset) + advance.min(0.0),
                        y: item.bbox.y,
                        width: advance.abs(),
                        height: item.bbox.height,
                    };
                    let baseline = transform.transform_point(Point {
                        x,
                        y: run.origin.y + f64::from(glyph.y_offset),
                    });
                    let rect = transform.transform_rect(local);
                    let scale = if item.bbox.height > 0.0 {
                        rect.height / item.bbox.height
                    } else {
                        1.0
                    };
                    out.push(Glyph {
                        page_index,
                        span: item.span,
                        rect,
                        baseline_y: baseline.y,
                        size: f64::from(run.font_size_pt) * scale,
                        chars,
                    });
                }
                x += advance;
            }
        }
        _ => {}
    }
}

/// Picks the glyph whose visible body is closest to `point`.
///
/// Bounding boxes in math overlap generously, so the distance is measured to the band where a
/// glyph has ink rather than to its box.
fn nearest_glyph(
    glyphs: &[Glyph],
    point: Point,
    radius_pt: f64,
    table: &SpanTable,
) -> Option<Glyph> {
    let mut best: Option<(f64, f64, Glyph)> = None;
    for glyph in glyphs {
        if table.get(glyph.span).is_none() {
            continue;
        }
        let dx = (glyph.rect.min_x() - point.x)
            .max(point.x - glyph.rect.max_x())
            .max(0.0);
        let from_middle = (point.y - (glyph.baseline_y - 0.27 * glyph.size)).abs();
        let dy = (from_middle - 0.4 * glyph.size).max(0.0);
        let distance = dx.hypot(dy);
        if distance > radius_pt {
            continue;
        }
        let closer = best.is_none_or(|(d, m, _)| {
            distance.total_cmp(&d).then(from_middle.total_cmp(&m)) == std::cmp::Ordering::Less
        });
        if closer {
            best = Some((distance, from_middle, *glyph));
        }
    }
    best.map(|(_, _, glyph)| glyph)
}

// ---------------------------------------------------------------------------
// Character folding
// ---------------------------------------------------------------------------

/// Up to four characters in the form both sides of the alignment are compared in: math alphabets
/// and accented letters reduced to plain letters, ligatures and typographic punctuation expanded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Folded {
    chars: [char; 4],
    len: u8,
}

impl Folded {
    fn from_text(text: &str) -> Self {
        let mut out = Self::default();
        for ch in text.chars() {
            out.push_folded(ch);
        }
        out
    }

    fn as_slice(&self) -> &[char] {
        &self.chars[..usize::from(self.len)]
    }

    fn push(&mut self, ch: char) {
        if let Some(slot) = self.chars.get_mut(usize::from(self.len)) {
            *slot = ch;
            self.len += 1;
        }
    }

    fn push_folded(&mut self, ch: char) {
        let expansion = match ch {
            '“' | '”' | '"' => "''",
            '‘' | '’' | '`' | '′' => "'",
            '–' => "--",
            '—' => "---",
            '−' | '‐' | '‑' => "-",
            '∗' => "*",
            '∣' => "|",
            'ﬀ' => "ff",
            'ﬁ' => "fi",
            'ﬂ' => "fl",
            'ﬃ' => "ffi",
            'ﬄ' => "ffl",
            _ => {
                if !ch.is_whitespace()
                    && !ch.is_control()
                    && !('\u{0300}'..='\u{036F}').contains(&ch)
                {
                    self.push(fold_letter(ch));
                }
                return;
            }
        };
        for c in expansion.chars() {
            self.push(c);
        }
    }
}

fn fold_letter(ch: char) -> char {
    let code = ch as u32;
    let offset = |base: char, n: u32| char::from_u32(base as u32 + n).unwrap_or(ch);
    match ch {
        // Mathematical alphanumeric symbols: 26 + 26 Latin letters, 58 Greek ones, or 10 digits
        // per style.
        '\u{1D400}'..='\u{1D6A3}' => match (code - 0x1D400) % 52 {
            n @ 0..=25 => offset('A', n),
            n => offset('a', n - 26),
        },
        '\u{1D6A8}'..='\u{1D7C9}' => match (code - 0x1D6A8) % 58 {
            17 => 'Θ',
            n @ 0..=24 => offset('Α', n),
            25 => '∇',
            n @ 26..=50 => offset('α', n - 26),
            51 => '∂',
            52 => 'ε',
            53 => 'θ',
            54 => 'κ',
            55 => 'φ',
            56 => 'ρ',
            _ => 'π',
        },
        '\u{1D7CE}'..='\u{1D7FF}' => offset('0', (code - 0x1D7CE) % 10),
        'ℂ' => 'C',
        'ℍ' | 'ℋ' => 'H',
        'ℕ' => 'N',
        'ℙ' => 'P',
        'ℚ' => 'Q',
        'ℝ' | 'ℛ' => 'R',
        'ℤ' => 'Z',
        'ℬ' => 'B',
        'ℰ' => 'E',
        'ℱ' => 'F',
        'ℐ' => 'I',
        'ℒ' => 'L',
        'ℳ' => 'M',
        'ℎ' => 'h',
        // Backends disagree on which of two shapes a Greek command draws.
        'ϵ' => 'ε',
        'ϑ' => 'θ',
        'ϕ' => 'φ',
        'ϱ' => 'ρ',
        'ϖ' => 'π',
        // `\'e` and `é` both draw one glyph; the accent command itself emits no character.
        'À'..='Å' => 'A',
        'Ç' => 'C',
        'È'..='Ë' => 'E',
        'Ì'..='Ï' => 'I',
        'Ñ' => 'N',
        'Ò'..='Ö' => 'O',
        'Ù'..='Ü' => 'U',
        'Ý' => 'Y',
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        _ => ch,
    }
}

// ---------------------------------------------------------------------------
// Source characters
// ---------------------------------------------------------------------------

/// One character the source is expected to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SourceChar {
    ch: char,
    /// Source that draws it: the character itself, or a whole command such as `\alpha`.
    range: ByteRange,
    in_math: bool,
}

/// Command that draws something of its own which its source does not spell out: a reference, a
/// numbered heading, a list item, or a user macro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Generator {
    /// What to select when a glyph is attributed to this command.
    range: ByteRange,
    /// End of the command's last braced argument.
    extent_end: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LexedSource {
    chars: Vec<SourceChar>,
    generators: Vec<Generator>,
}

impl LexedSource {
    fn within(&self, range: ByteRange) -> Self {
        Self {
            chars: self
                .chars
                .iter()
                .filter(|c| range.contains_offset(c.range.start))
                .copied()
                .collect(),
            generators: self
                .generators
                .iter()
                .filter(|g| range.contains_offset(g.range.start))
                .copied()
                .collect(),
        }
    }
}

/// Commands whose arguments a block repeats, if it draws text written elsewhere in the file.
fn generating_commands(block_text: &str) -> Option<&'static [&'static str]> {
    let trimmed = block_text.trim_start();
    if trimmed.starts_with("\\maketitle") {
        Some(&["title", "author", "date"])
    } else if trimmed.starts_with("\\tableofcontents") {
        Some(&["section", "subsection", "subsubsection", "chapter", "part"])
    } else {
        None
    }
}

struct Lexer<'a> {
    text: &'a str,
    pos: usize,
    end: usize,
    in_math: bool,
    /// Math state to return to at each open brace.
    groups: Vec<bool>,
    out: LexedSource,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str, range: ByteRange) -> Self {
        Self {
            text,
            pos: range.start,
            end: range.end.min(text.len()),
            in_math: false,
            groups: Vec::new(),
            out: LexedSource::default(),
        }
    }

    fn lex(text: &'a str, range: ByteRange) -> LexedSource {
        let mut lexer = Self::new(text, range);
        lexer.run();
        lexer.out
    }

    /// Lexes only the first braced argument of each of `commands`, in file order.
    fn lex_arguments_of(text: &'a str, commands: &[&str]) -> LexedSource {
        let whole = ByteRange {
            start: 0,
            end: text.len(),
        };
        let mut scan = Self::new(text, whole);
        let mut out = LexedSource::default();
        while let Some(ch) = scan.peek() {
            match ch {
                '%' => scan.skip_comment(),
                '\\' => {
                    let name = scan.take_command_name();
                    if !commands.contains(&name) {
                        continue;
                    }
                    scan.skip_optional_argument();
                    if let Some(argument) = scan.take_braced_argument() {
                        let lexed = Self::lex(text, argument);
                        out.chars.extend(lexed.chars);
                        out.generators.extend(lexed.generators);
                    }
                }
                _ => scan.pos += ch.len_utf8(),
            }
        }
        out
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.pos..self.end).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn emit(&mut self, ch: char, range: ByteRange) {
        for &folded in Folded::from_text(ch.encode_utf8(&mut [0; 4])).as_slice() {
            self.out.chars.push(SourceChar {
                ch: folded,
                range,
                in_math: self.in_math,
            });
        }
    }

    fn emit_raw_until(&mut self, end: usize) {
        while self.pos < end {
            let Some(ch) = self.peek() else { break };
            let start = self.pos;
            self.pos += ch.len_utf8();
            self.emit(
                ch,
                ByteRange {
                    start,
                    end: self.pos,
                },
            );
        }
    }

    fn run(&mut self) {
        while let Some(ch) = self.peek() {
            let start = self.pos;
            match ch {
                '\\' => self.command(),
                '%' => self.skip_comment(),
                '$' => {
                    self.pos += if self.rest().starts_with("$$") { 2 } else { 1 };
                    self.in_math = !self.in_math;
                }
                '{' => {
                    self.groups.push(self.in_math);
                    self.pos += 1;
                }
                '}' => {
                    if let Some(outer) = self.groups.pop() {
                        self.in_math = outer;
                    }
                    self.pos += 1;
                }
                '~' | '&' | '#' => self.pos += 1,
                '^' | '_' if self.in_math => self.pos += 1,
                _ => {
                    self.pos += ch.len_utf8();
                    self.emit(
                        ch,
                        ByteRange {
                            start,
                            end: self.pos,
                        },
                    );
                }
            }
        }
    }

    fn skip_comment(&mut self) {
        self.pos = match self.rest().find('\n') {
            Some(len) => self.pos + len + 1,
            None => self.end,
        };
    }

    /// Consumes a command name including its backslash and star, returning the bare name.
    ///
    /// Control symbols such as `\%` are returned as that one character.
    fn take_command_name(&mut self) -> &'a str {
        let after = self.rest().get(1..).unwrap_or("");
        let letters = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let len = if letters > 0 {
            letters
        } else {
            after.chars().next().map_or(0, char::len_utf8)
        };
        self.pos += 1 + len;
        if letters > 0 && self.rest().starts_with('*') {
            self.pos += 1;
        }
        &after[..len]
    }

    fn skip_whitespace(&mut self) {
        let rest = self.rest();
        self.pos += rest.len() - rest.trim_start().len();
    }

    fn skip_optional_argument(&mut self) {
        let before = self.pos;
        self.skip_whitespace();
        let rest = self.rest();
        match rest.find(']') {
            Some(close) if rest.starts_with('[') => self.pos += close + 1,
            _ => self.pos = before,
        }
    }

    /// Consumes a `{...}` argument, returning the range between its braces.
    fn take_braced_argument(&mut self) -> Option<ByteRange> {
        let before = self.pos;
        self.skip_whitespace();
        let Some(len) = braced_len(self.rest()) else {
            self.pos = before;
            return None;
        };
        let start = self.pos + 1;
        self.pos += len;
        Some(ByteRange {
            start,
            end: self.pos - 1,
        })
    }

    /// Offset just past the braced arguments that follow, without consuming them.
    fn arguments_end(&self) -> usize {
        let mut end = self.pos;
        while let Some(len) = self.text.get(end..self.end).and_then(braced_len) {
            end += len;
        }
        end
    }

    fn command(&mut self) {
        let start = self.pos;
        let name = self.take_command_name();
        let range = ByteRange {
            start,
            end: self.pos,
        };
        if let Some(text) = command_rendered_text(name) {
            for ch in text.chars() {
                self.emit(ch, range);
            }
            return;
        }
        match name {
            "(" | "[" => self.in_math = true,
            ")" | "]" => self.in_math = false,
            "\\" => self.skip_optional_argument(),
            "{" | "}" | "$" | "%" | "&" | "#" | "_" | "|" => {
                for ch in name.chars() {
                    self.emit(ch, range);
                }
            }
            "begin" => self.begin_environment(),
            "end" => {
                if self.take_braced_argument().is_some_and(|env| {
                    self.text
                        .get(env.to_range())
                        .is_some_and(is_math_environment)
                }) {
                    self.in_math = false;
                }
            }
            "verb" => {
                if let Some(delimiter) = self.peek() {
                    self.pos += delimiter.len_utf8();
                    let len = self.rest().find(delimiter).unwrap_or(0);
                    self.emit_raw_until(self.pos + len);
                    self.pos += delimiter.len_utf8();
                }
            }
            "url" => {
                if let Some(argument) = self.take_braced_argument() {
                    let after = self.pos;
                    self.pos = argument.start;
                    self.emit_raw_until(argument.end);
                    self.pos = after;
                }
            }
            // Text inside math selects by word, like any other text.
            "text" | "textrm" | "textnormal" | "mathrm" | "mathit" | "mathsf" | "mathtt"
            | "operatorname"
                if self.in_math =>
            {
                if self.peek() == Some('{') {
                    self.groups.push(true);
                    self.in_math = false;
                    self.pos += 1;
                }
            }
            "ref" | "eqref" | "pageref" | "autoref" | "cref" | "Cref" | "nameref" | "cite"
            | "citep" | "citet" | "citeauthor" | "citeyear" | "parencite" | "textcite" => {
                self.skip_optional_argument();
                self.skip_optional_argument();
                let _ = self.take_braced_argument();
                self.out.generators.push(Generator {
                    range: ByteRange {
                        start,
                        end: self.pos,
                    },
                    extent_end: self.pos,
                });
            }
            "label" | "includegraphics" | "input" | "include" | "vspace" | "hspace" | "color"
            | "bibliographystyle" | "bibliography" | "addbibresource" | "nocite" | "tag"
            | "cmidrule" | "cline" | "pagestyle" | "thispagestyle" => {
                self.skip_optional_argument();
                let _ = self.take_braced_argument();
            }
            "rule" | "setlength" | "addtolength" => {
                self.skip_optional_argument();
                let _ = self.take_braced_argument();
                let _ = self.take_braced_argument();
            }
            "newcommand" | "renewcommand" | "providecommand" => {
                let _ = self.take_braced_argument();
                self.skip_optional_argument();
                self.skip_optional_argument();
                let _ = self.take_braced_argument();
            }
            "textcolor" | "colorbox" | "href" | "parbox" => {
                let _ = self.take_braced_argument();
            }
            "multicolumn" | "multirow" => {
                let _ = self.take_braced_argument();
                let _ = self.take_braced_argument();
            }
            _ if is_silent_command(name) => {}
            _ => {
                if matches!(
                    name,
                    "section" | "subsection" | "subsubsection" | "chapter" | "caption" | "footnote"
                ) {
                    self.skip_optional_argument();
                }
                if name.chars().all(|c| c.is_ascii_alphabetic()) && !name.is_empty() {
                    self.out.generators.push(Generator {
                        range,
                        extent_end: self.arguments_end(),
                    });
                }
            }
        }
    }

    fn begin_environment(&mut self) {
        let Some(env) = self
            .take_braced_argument()
            .and_then(|r| self.text.get(r.to_range()))
        else {
            return;
        };
        if is_math_environment(env) {
            self.in_math = true;
        }
        match env.trim_end_matches('*') {
            "verbatim" | "lstlisting" | "minted" => {
                let closing = format!("\\end{{{env}}}");
                let len = self.rest().find(&closing).unwrap_or(self.rest().len());
                self.emit_raw_until(self.pos + len);
            }
            "tabular" | "array" | "tabularx" | "longtable" | "minipage" => {
                self.skip_optional_argument();
                while self.take_braced_argument().is_some() {}
            }
            "figure" | "table" | "enumerate" | "itemize" | "description" => {
                self.skip_optional_argument();
            }
            _ => {}
        }
    }
}

/// Byte length of the `{...}` group `src` starts with, if it is closed.
fn braced_len(src: &str) -> Option<usize> {
    if !src.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (offset, byte) in src.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_math_environment(env: &str) -> bool {
    matches!(
        env.trim_end_matches('*'),
        "equation"
            | "align"
            | "gather"
            | "multline"
            | "eqnarray"
            | "displaymath"
            | "math"
            | "flalign"
            | "alignat"
    )
}

/// Commands that change how their arguments look, or lay things out, without drawing characters.
fn is_silent_command(name: &str) -> bool {
    matches!(
        name,
        "textbf"
            | "textit"
            | "emph"
            | "texttt"
            | "textrm"
            | "textsf"
            | "textsc"
            | "textnormal"
            | "text"
            | "underline"
            | "bfseries"
            | "itshape"
            | "ttfamily"
            | "mathbf"
            | "mathbb"
            | "mathcal"
            | "mathfrak"
            | "mathrm"
            | "mathit"
            | "mathsf"
            | "mathtt"
            | "boldsymbol"
            | "bm"
            | "operatorname"
            | "frac"
            | "dfrac"
            | "tfrac"
            | "left"
            | "right"
            | "middle"
            | "big"
            | "bigl"
            | "bigr"
            | "bigm"
            | "Big"
            | "Bigl"
            | "Bigr"
            | "Bigm"
            | "bigg"
            | "biggl"
            | "biggr"
            | "Bigg"
            | "Biggl"
            | "Biggr"
            | "displaystyle"
            | "textstyle"
            | "limits"
            | "nolimits"
            | "nonumber"
            | "notag"
            | "quad"
            | "qquad"
            | "centering"
            | "noindent"
            | "par"
            | "newpage"
            | "clearpage"
            | "hline"
            | "toprule"
            | "midrule"
            | "bottomrule"
            | "tiny"
            | "scriptsize"
            | "footnotesize"
            | "small"
            | "normalsize"
            | "large"
            | "Large"
            | "LARGE"
            | "huge"
            | "Huge"
    )
}

// ---------------------------------------------------------------------------
// Alignment
// ---------------------------------------------------------------------------

/// Glyphs matched with the source characters that drew them.
struct Aligned {
    glyphs: Vec<Glyph>,
    source: LexedSource,
    bounds: ByteRange,
    /// Characters of all glyphs, with the index of the glyph each belongs to.
    drawn: Vec<char>,
    owner: Vec<usize>,
    /// Source character matched with each drawn one.
    matches: Vec<Option<usize>>,
}

impl Aligned {
    fn new(glyphs: Vec<Glyph>, source: LexedSource, bounds: ByteRange) -> Self {
        let mut drawn = Vec::new();
        let mut owner = Vec::new();
        for (index, glyph) in glyphs.iter().enumerate() {
            for &ch in glyph.chars.as_slice() {
                drawn.push(ch);
                owner.push(index);
            }
        }
        let matches = align(&drawn, &source.chars);
        Self {
            glyphs,
            source,
            bounds,
            drawn,
            owner,
            matches,
        }
    }

    /// Source range to select for `clicked`, and the page area that range draws.
    fn source_of(&self, clicked: &Glyph, text: &str) -> Option<(ByteRange, Rect)> {
        let clicked_index = self.glyphs.iter().position(|g| g == clicked)?;
        let first = self.owner.iter().position(|&o| o == clicked_index)?;
        let matched = (first..self.owner.len())
            .take_while(|&i| self.owner[i] == clicked_index)
            .find_map(|i| self.matches[i]);
        let (range, selected) = match matched {
            Some(source_index) => {
                let range = selection_around(&self.source.chars, source_index, text);
                (range, self.drawn_by(range))
            }
            None => {
                let stretch = self.unmatched_stretch(first);
                (self.generator_of(&stretch)?, stretch.collect())
            }
        };

        // A word can continue on the next line or page; highlight only the part that was clicked.
        let pdf_rect = selected
            .into_iter()
            .map(|i| &self.glyphs[self.owner[i]])
            .filter(|g| g.is_on_line_of(clicked))
            .fold(clicked.rect, |area, g| area.union(&g.rect));
        Some((range, pdf_rect))
    }

    /// Page areas drawn by the word, symbol, or command at `offset`.
    fn drawn_at(&self, offset: usize, text: &str) -> Vec<(u32, Rect)> {
        let selected = match char_at_cursor(&self.source.chars, offset, text) {
            Some(index) => self.drawn_by(selection_around(&self.source.chars, index, text)),
            None => self.generated_at(offset),
        };
        let mut lines: Vec<(Glyph, Rect)> = Vec::new();
        for glyph in selected.into_iter().map(|i| self.glyphs[self.owner[i]]) {
            match lines.last_mut() {
                Some((first, area)) if glyph.is_on_line_of(first) => {
                    *area = area.union(&glyph.rect);
                }
                _ => lines.push((glyph, glyph.rect)),
            }
        }
        lines
            .into_iter()
            .map(|(first, area)| (first.page_index, area))
            .collect()
    }

    /// Drawn characters matched with source inside `range`.
    fn drawn_by(&self, range: ByteRange) -> Vec<usize> {
        (0..self.drawn.len())
            .filter(|&i| {
                self.matches[i].is_some_and(|m| {
                    let r = self.source.chars[m].range;
                    r.start >= range.start && r.end <= range.end
                })
            })
            .collect()
    }

    /// Drawn characters attributed to the command whose own source encloses `offset`.
    fn generated_at(&self, offset: usize) -> Vec<usize> {
        let at_cursor = |r: ByteRange| r.contains_inclusive(offset);
        if !self.source.generators.iter().any(|g| at_cursor(g.range)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.drawn.len() {
            if self.matches[i].is_some() {
                i += 1;
                continue;
            }
            let stretch = self.unmatched_stretch(i);
            i = stretch.end;
            if self.generator_of(&stretch).is_some_and(at_cursor) {
                out.extend(stretch);
            }
        }
        out
    }

    /// The run of drawn characters around `i` that the source does not spell out.
    fn unmatched_stretch(&self, i: usize) -> Range<usize> {
        let start = (0..i)
            .rev()
            .find(|&k| self.matches[k].is_some())
            .map_or(0, |k| k + 1);
        let end = (i..self.drawn.len())
            .find(|&k| self.matches[k].is_some())
            .unwrap_or(self.drawn.len());
        start..end
    }

    /// Attributes an unmatched stretch to a command between the source of its neighbors.
    fn generator_of(&self, stretch: &Range<usize>) -> Option<ByteRange> {
        let neighbor = |i: Option<usize>| {
            let index = (*self.matches.get(i?)?)?;
            self.source.chars.get(index)
        };
        let previous = neighbor(stretch.start.checked_sub(1));
        let next = neighbor(Some(stretch.end));
        if is_equation_number(&self.drawn[stretch.clone()]) && previous.is_some_and(|c| c.in_math) {
            return None;
        }
        generator_between(
            &self.source.generators,
            previous.map_or(self.bounds.start, |c| c.range.end),
            next.map_or(self.bounds.end, |c| c.range.start),
        )
    }
}

/// Picks the source character a cursor at `offset` is on. A cursor just behind a word is on that
/// word, not on the space or punctuation after it.
fn char_at_cursor(chars: &[SourceChar], offset: usize, text: &str) -> Option<usize> {
    let after = chars.iter().position(|c| c.range.contains_offset(offset));
    let before = chars.iter().rposition(|c| c.range.end == offset);
    let is_word = |&i: &usize| {
        text.get(chars[i].range.to_range())
            .is_some_and(|s| s.starts_with(|c: char| c.is_alphanumeric() || c == '\\'))
    };
    after
        .filter(is_word)
        .or(before.filter(is_word))
        .or(after)
        .or(before)
}

/// Expands a matched character to what a user would call "the thing I clicked": a word in text, a
/// number or single symbol in math, or the command that drew it.
fn selection_around(chars: &[SourceChar], index: usize, text: &str) -> ByteRange {
    let SourceChar { range, in_math, .. } = chars[index];
    let source = text.get(range.to_range()).unwrap_or("");
    let Some(ch) = source.chars().next() else {
        return range;
    };
    let joins: fn(char) -> bool = if in_math {
        |c| c.is_ascii_digit()
    } else {
        char::is_alphanumeric
    };
    // A mark between two joining characters belongs to them: "don't", or "3.14" in math.
    let mark = if in_math { '.' } else { '\'' };
    let before = text.get(..range.start).unwrap_or("");
    let after = text.get(range.end..).unwrap_or("");
    let clicked_inner_mark = ch == mark && before.ends_with(joins) && after.starts_with(joins);
    if !joins(ch) && !clicked_inner_mark {
        return range;
    }

    let mut start = range.start;
    let mut iter = before.char_indices().rev().peekable();
    while let Some((offset, c)) = iter.next() {
        let is_inner_mark = c == mark && iter.peek().is_some_and(|&(_, p)| joins(p));
        if !joins(c) && !is_inner_mark {
            break;
        }
        // The end of a command name is not part of the word after it, as in `\alpha2`.
        start = offset;
    }
    if let Some(command) = chars[..index]
        .iter()
        .rev()
        .take_while(|c| c.range.end > start)
        .find(|c| text[c.range.to_range()].starts_with('\\'))
    {
        start = command.range.end;
    }

    let mut end = range.end;
    let mut iter = after.char_indices().peekable();
    while let Some((offset, c)) = iter.next() {
        let is_inner_mark = c == mark && iter.peek().is_some_and(|&(_, n)| joins(n));
        if !joins(c) && !is_inner_mark {
            break;
        }
        end = range.end + offset + c.len_utf8();
    }
    ByteRange { start, end }
}

/// Whether `drawn` is an automatic number such as `(2)` or `(1.4)`, which no command stands for.
fn is_equation_number(drawn: &[char]) -> bool {
    matches!(drawn, ['(', number @ .., ')']
        if !number.is_empty() && number.iter().all(|c| c.is_ascii_digit() || *c == '.'))
}

/// Picks the command that explains glyphs drawn between two source offsets.
fn generator_between(generators: &[Generator], start: usize, end: usize) -> Option<ByteRange> {
    let mut inside = generators
        .iter()
        .filter(|g| g.range.start >= start && g.range.end <= end);
    if let Some(first) = inside.next() {
        // With several candidates, selecting them all is the most that can honestly be said.
        let last = inside.next_back().unwrap_or(first);
        return Some(ByteRange {
            start: first.range.start,
            end: last.range.end,
        });
    }
    // Otherwise a macro that wraps this position, such as the closing bar of `\norm{x}`.
    generators
        .iter()
        .rev()
        .find(|g| g.range.start < start && g.extent_end > start)
        .map(|g| g.range)
}

/// Character of one of the two sequences being aligned.
#[derive(Debug, Clone, Copy)]
struct Symbol {
    index: usize,
    ch: char,
    /// Whether nothing, not even a space or command, separates it from the previous character.
    joined: bool,
}

/// Matches every drawn character with the source character that produced it, where one exists.
fn align(drawn: &[char], source: &[SourceChar]) -> Vec<Option<usize>> {
    let mut matches = vec![None; drawn.len()];
    let mut used = vec![false; source.len()];
    for round in 0..MAX_ALIGN_ROUNDS {
        let open_drawn: Vec<usize> = (0..drawn.len()).filter(|&i| matches[i].is_none()).collect();
        let open_source: Vec<usize> = (0..source.len()).filter(|&j| !used[j]).collect();
        if open_drawn.is_empty() || open_source.is_empty() {
            break;
        }
        let a: Vec<Symbol> = open_drawn
            .iter()
            .map(|&i| Symbol {
                index: i,
                ch: drawn[i],
                joined: true,
            })
            .collect();
        let b: Vec<Symbol> = open_source
            .iter()
            .map(|&j| Symbol {
                index: j,
                ch: source[j].ch,
                joined: j > 0 && source[j - 1].range.end == source[j].range.start,
            })
            .collect();
        let pairs = align_long(&a, &b);

        let mut progressed = false;
        let mut run_start = 0;
        while run_start < pairs.len() {
            let run_len = 1 + pairs[run_start..]
                .windows(2)
                .take_while(|w| w[1].0 == w[0].0 + 1 && w[1].1 == w[0].1 + 1)
                .count();
            let run = &pairs[run_start..run_start + run_len];
            run_start += run_len;
            if run_len < MIN_DISPLACED_RUN
                && (is_word_fragment(source, &pairs, run)
                    || round > 0 && !is_near_neighbors(&matches, run[0].0, run[0].1))
            {
                continue;
            }
            for &(i, j) in run {
                matches[i] = Some(j);
                used[j] = true;
            }
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    matches
}

/// Whether `run` covers only part of a source word whose other letters were not drawn next to it,
/// which means the letters coincide by chance.
fn is_word_fragment(
    source: &[SourceChar],
    pairs: &[(usize, usize)],
    run: &[(usize, usize)],
) -> bool {
    let same_word = |left: usize, right: usize| {
        let (Some(l), Some(r)) = (source.get(left), source.get(right)) else {
            return false;
        };
        let joins = |c: char| c.is_ascii_digit() || (!l.in_math && c.is_alphanumeric());
        l.range.end == r.range.start && joins(l.ch) && joins(r.ch)
    };
    // One other character may stand in between, such as a hyphen at a line break.
    let drawn_beside = |j: usize, i: usize| {
        pairs
            .binary_search_by_key(&j, |&(_, source_index)| source_index)
            .is_ok_and(|at| pairs[at].0.abs_diff(i) <= 2)
    };
    let (Some(&(first_i, first_j)), Some(&(last_i, last_j))) = (run.first(), run.last()) else {
        return false;
    };
    let cut_before =
        first_j > 0 && same_word(first_j - 1, first_j) && !drawn_beside(first_j - 1, first_i);
    let cut_after = same_word(last_j, last_j + 1) && !drawn_beside(last_j + 1, last_i);
    cut_before || cut_after
}

/// Whether pairing drawn character `i` with source character `j` fits what surrounds `i`.
fn is_near_neighbors(matches: &[Option<usize>], i: usize, j: usize) -> bool {
    let near = |m: &Option<usize>| m.is_some_and(|m| m.abs_diff(j) <= MAX_DISPLACED_DISTANCE);
    matches[i.saturating_sub(MAX_DISPLACED_DISTANCE)..i]
        .iter()
        .rev()
        .find(|m| m.is_some())
        .is_some_and(near)
        || matches[i + 1..]
            .iter()
            .take(MAX_DISPLACED_DISTANCE)
            .find(|m| m.is_some())
            .is_some_and(near)
}

/// Aligns two sequences into pairs of their indices, splitting them at unmistakable common passages when
/// they are too long to compare as a whole.
fn align_long(a: &[Symbol], b: &[Symbol]) -> Vec<(usize, usize)> {
    if a.len().saturating_mul(b.len()) <= MAX_ALIGN_CELLS {
        return align_exact(a, b);
    }
    let mut out = Vec::new();
    let (mut a_from, mut b_from) = (0, 0);
    for (a_at, b_at) in common_anchors(a, b) {
        if a_at < a_from || b_at < b_from {
            continue;
        }
        out.extend(align_bounded(&a[a_from..a_at], &b[b_from..b_at]));
        out.extend((0..ANCHOR_LEN).map(|k| (a[a_at + k].index, b[b_at + k].index)));
        a_from = a_at + ANCHOR_LEN;
        b_from = b_at + ANCHOR_LEN;
    }
    out.extend(align_bounded(&a[a_from..], &b[b_from..]));
    out
}

fn align_bounded(a: &[Symbol], b: &[Symbol]) -> Vec<(usize, usize)> {
    if a.len().saturating_mul(b.len()) <= MAX_ALIGN_CELLS {
        align_exact(a, b)
    } else {
        Vec::new()
    }
}

/// Positions of character sequences that occur exactly once on each side, in an order both share.
fn common_anchors(a: &[Symbol], b: &[Symbol]) -> Vec<(usize, usize)> {
    fn unique_grams(s: &[Symbol]) -> HashMap<[char; ANCHOR_LEN], Option<usize>> {
        let mut grams = HashMap::new();
        for (at, window) in s.windows(ANCHOR_LEN).enumerate() {
            let key = std::array::from_fn(|k| window[k].ch);
            grams
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(at));
        }
        grams
    }
    let in_b = unique_grams(b);
    let mut common: Vec<(usize, usize)> = unique_grams(a)
        .into_iter()
        .filter_map(|(gram, at)| Some((at?, (*in_b.get(&gram)?)?)))
        .collect();
    common.sort_unstable();

    // Longest subsequence increasing on both sides.
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; common.len()];
    for (i, &(_, b_at)) in common.iter().enumerate() {
        let len = tails.partition_point(|&t| common[t].1 < b_at);
        previous[i] = len.checked_sub(1).map(|l| tails[l]);
        if len == tails.len() {
            tails.push(i);
        } else {
            tails[len] = i;
        }
    }
    let mut chain = Vec::with_capacity(tails.len());
    let mut cursor = tails.last().copied();
    while let Some(i) = cursor {
        chain.push(common[i]);
        cursor = previous[i];
    }
    chain.reverse();
    chain
}

/// Optimal alignment that prefers long unbroken stretches over scattered single characters, so
/// that letters a macro happens to draw do not steal those of the words around it.
fn align_exact(a: &[Symbol], b: &[Symbol]) -> Vec<(usize, usize)> {
    const FIRST_SCORE: u32 = 1;
    const CONTINUED_SCORE: u32 = 2;
    const JOINED_SCORE: u32 = 3;
    const SKIP_A: u8 = 1;
    const SKIP_B: u8 = 2;
    const CONTINUES: u8 = 4;

    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let width = b.len() + 1;
    let mut trace = vec![0u8; (a.len() + 1) * width];
    // Best score of each prefix pair, and best score of one ending in a match, for two rows.
    let mut best_above = vec![0u32; width];
    let mut best = vec![0u32; width];
    let mut matched_above = vec![0u32; width];
    let mut matched = vec![0u32; width];
    for i in 1..=a.len() {
        best[0] = 0;
        matched[0] = 0;
        for j in 1..=b.len() {
            let mut cell = 0u8;
            matched[j] = 0;
            if a[i - 1].ch == b[j - 1].ch {
                let start = best_above[j - 1] + FIRST_SCORE;
                matched[j] = start;
                let bonus = if b[j - 1].joined {
                    JOINED_SCORE
                } else {
                    CONTINUED_SCORE
                };
                if matched_above[j - 1] > 0 && matched_above[j - 1] + bonus >= start {
                    matched[j] = matched_above[j - 1] + bonus;
                    cell |= CONTINUES;
                }
            }
            let skipped = best_above[j].max(best[j - 1]);
            if matched[j] > skipped {
                best[j] = matched[j];
            } else {
                best[j] = skipped;
                cell |= if best_above[j] >= best[j - 1] {
                    SKIP_A
                } else {
                    SKIP_B
                };
            }
            trace[i * width + j] = cell;
        }
        std::mem::swap(&mut best, &mut best_above);
        std::mem::swap(&mut matched, &mut matched_above);
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (a.len(), b.len());
    let mut in_run = false;
    while i > 0 && j > 0 {
        let cell = trace[i * width + j];
        if !in_run && cell & SKIP_A != 0 {
            i -= 1;
        } else if !in_run && cell & SKIP_B != 0 {
            j -= 1;
        } else {
            out.push((a[i - 1].index, b[j - 1].index));
            in_run = cell & CONTINUES != 0;
            i -= 1;
            j -= 1;
        }
    }
    out.reverse();
    out
}
