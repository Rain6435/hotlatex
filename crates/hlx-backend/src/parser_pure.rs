//! Pure-Rust resilient incremental LaTeX CST parser.
//!
//! Used when the `tree-sitter-parser` feature is disabled or when targeting
//! `wasm32-unknown-unknown`, providing zero C dependencies and full parity with
//! the `tree-sitter-latex` frontend.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use hlx_span::ByteRange;

use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::parser::{
    ExtractedBlock, ParsedFile, RawBlockKind, contains_blank_line, make_syntax_diagnostic,
    push_trimmed_block, shift_usize, split_paragraphs_on_blank_lines,
};

/// Node category in the pure-Rust LaTeX concrete syntax tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CstNodeKind {
    /// Synthetic root node for a parsed unit.
    Document,
    /// Line comment (`%...\n`).
    Comment,
    /// Control sequence (`\foo`, `\\`, `\%`, `\$`, `\{`, `\}`, etc.).
    Command,
    /// Mandatory brace group (`{...}`).
    CurlyGroup,
    /// Optional bracket group (`[...]`).
    BracketGroup,
    /// LaTeX environment (`\begin{env}...\end{env}`).
    Environment,
    /// Opening `\begin{env}` tag.
    BeginTag,
    /// Closing `\end{env}` tag.
    EndTag,
    /// Inline math expression (`$...$`, `\(...\)`).
    InlineMath,
    /// Display math expression (`$$...$$`, `\[...\]`, math environments).
    DisplayMath,
    /// Blank-line paragraph break separator.
    ParagraphBreak,
    /// Table column alignment separator (`&`).
    TableCellSep,
    /// Table / display-math row separator (`\\`).
    RowSep,
    /// Superscript operator (`^`).
    Superscript,
    /// Subscript operator (`_`).
    Subscript,
    /// Plain text run.
    Text,
    /// Unparsed raw body inside `verbatim`, `lstlisting`, `minted`, or `comment`.
    VerbatimBody,
    /// Error-recovery node wrapping malformed or unclosed syntax.
    Error,
}

/// Concrete syntax tree node with offsets relative to its enclosing [`CstUnit::base_offset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CstNode {
    pub(crate) kind: CstNodeKind,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) children: Vec<CstNode>,
}

impl CstNode {
    fn leaf(kind: CstNodeKind, start: usize, end: usize) -> Self {
        Self {
            kind,
            start,
            end,
            children: Vec::new(),
        }
    }

    fn branch(kind: CstNodeKind, start: usize, end: usize, children: Vec<CstNode>) -> Self {
        Self {
            kind,
            start,
            end,
            children,
        }
    }

    #[cfg(test)]
    fn contains_kind(&self, target: CstNodeKind) -> bool {
        if self.kind == target {
            return true;
        }
        self.children.iter().any(|c| c.contains_kind(target))
    }
}

/// Parse diagnostic captured during pure-Rust CST construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CstError {
    /// Byte offset relative to the enclosing [`CstUnit::base_offset`], or absolute for
    /// [`PureSyntaxTree::file_errors`].
    pub(crate) offset: usize,
    pub(crate) code: DiagnosticCode,
    pub(crate) message: String,
}

/// Independently reusable top-level syntax unit corresponding to one extracted block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CstUnit {
    pub(crate) base_offset: usize,
    pub(crate) len: usize,
    pub(crate) in_document_body: bool,
    pub(crate) block_kind: RawBlockKind,
    pub(crate) content_hash: [u8; 32],
    pub(crate) node: Arc<CstNode>,
    pub(crate) errors: Arc<[CstError]>,
}

impl CstUnit {
    fn end(&self) -> usize {
        self.base_offset.saturating_add(self.len)
    }
}

/// Pure-Rust incremental LaTeX syntax tree stored inside [`ParsedFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PureSyntaxTree {
    pub(crate) has_document_env: bool,
    pub(crate) doc_begin_range: Option<ByteRange>,
    pub(crate) doc_end_range: Option<ByteRange>,
    pub(crate) units: Vec<CstUnit>,
    pub(crate) file_errors: Vec<CstError>,
}

impl PureSyntaxTree {
    /// Performs a full resilient parse of `text` into top-level [`CstUnit`]s.
    pub(crate) fn parse_document(text: &str) -> Self {
        let doc_bounds = find_document_boundaries(text);
        match doc_bounds {
            DocBounds::None => {
                let (units, mut file_errors) = parse_zone(text, 0, text.len(), true, None);
                // Any leftover errors when there is no document env stay attached to file_errors
                // only if they were not already associated with a unit.
                file_errors.shrink_to_fit();
                Self {
                    has_document_env: false,
                    doc_begin_range: None,
                    doc_end_range: None,
                    units,
                    file_errors,
                }
            }
            DocBounds::Found {
                begin_range,
                end_range,
            } => {
                let (mut units, mut file_errors) =
                    parse_zone(text, 0, begin_range.start, false, None);

                let body_end = end_range.map_or(text.len(), |r| r.start);
                let (body_units, body_errors) =
                    parse_zone(text, begin_range.end, body_end, true, Some("document"));
                units.extend(body_units);
                file_errors.extend(body_errors);

                if end_range.is_none() {
                    file_errors.push(CstError {
                        offset: begin_range.start,
                        code: DiagnosticCode::UnclosedEnvironment,
                        message: "unclosed environment `document`".to_owned(),
                    });
                }

                Self {
                    has_document_env: true,
                    doc_begin_range: Some(begin_range),
                    doc_end_range: end_range,
                    units,
                    file_errors,
                }
            }
        }
    }

    /// Incrementally updates this syntax tree for an edit described by `(old_range, byte_delta)`.
    ///
    /// Re-parses only the affected sibling block window when the edit cannot affect document
    /// environment boundaries or cross-block nesting, shifting trailing unit offsets in O(1)
    /// per unit while reusing `Arc<CstNode>`, `Arc<[CstError]>`, and `content_hash`.
    pub(crate) fn update_incremental(
        &self,
        old_text: &str,
        new_text: &str,
        old_range: &Range<usize>,
        byte_delta: isize,
        replacement_str: &str,
    ) -> Self {
        if let Some(updated) =
            self.try_update_window(old_text, new_text, old_range, byte_delta, replacement_str)
        {
            return updated;
        }
        Self::parse_document(new_text)
    }

    fn try_update_window(
        &self,
        old_text: &str,
        new_text: &str,
        old_range: &Range<usize>,
        byte_delta: isize,
        replacement_str: &str,
    ) -> Option<Self> {
        if !self.file_errors.is_empty() {
            return None;
        }

        let old_slice = old_text.get(old_range.start..old_range.end)?;
        if mentions_document_boundary(old_slice) || mentions_document_boundary(replacement_str) {
            return None;
        }

        // Reject edits that touch `\begin{document}` or `\end{document}` or fall after `\end{document}`.
        let (zone_start_limit, zone_end_limit, in_body, edit_in_preamble) =
            if let Some(doc_begin) = self.doc_begin_range {
                if ranges_touch(old_range, doc_begin) {
                    return None;
                }
                if let Some(doc_end) = self.doc_end_range {
                    if ranges_touch(old_range, doc_end) || old_range.start >= doc_end.end {
                        return None;
                    }
                    if old_range.end <= doc_begin.start {
                        (0, doc_begin.start, false, true)
                    } else if old_range.start >= doc_begin.end && old_range.end <= doc_end.start {
                        (doc_begin.end, doc_end.start, true, false)
                    } else {
                        return None;
                    }
                } else if old_range.end <= doc_begin.start {
                    (0, doc_begin.start, false, true)
                } else if old_range.start >= doc_begin.end {
                    (doc_begin.end, old_text.len(), true, false)
                } else {
                    return None;
                }
            } else {
                (0, old_text.len(), true, false)
            };

        // Locate the contiguous slice of units inside the same zone.
        let zone_unit_start = self
            .units
            .iter()
            .position(|u| u.in_document_body == in_body)
            .unwrap_or(self.units.len());
        let zone_unit_end = self.units[zone_unit_start..]
            .iter()
            .position(|u| u.in_document_body != in_body)
            .map_or(self.units.len(), |rel| zone_unit_start + rel);

        // Find units overlapping or touching the edit range within the zone.
        let mut first = zone_unit_end;
        let mut last = zone_unit_start;
        for (idx, u) in self.units[zone_unit_start..zone_unit_end]
            .iter()
            .enumerate()
        {
            let abs_idx = zone_unit_start + idx;
            let u_end = u.end();
            if u_end >= old_range.start && u.base_offset <= old_range.end {
                if first == zone_unit_end {
                    first = abs_idx;
                }
                last = abs_idx + 1;
            }
        }

        if first == zone_unit_end {
            // Pure insertion/deletion in whitespace between units.
            let insert_pos = self.units[zone_unit_start..zone_unit_end]
                .iter()
                .position(|u| u.base_offset > old_range.end)
                .map_or(zone_unit_end, |rel| zone_unit_start + rel);
            first = insert_pos;
            last = insert_pos;
        }

        // Expand window by 1 sibling on each side within the same zone so blank-line
        // paragraph splits and merges are always handled cleanly.
        if first > zone_unit_start {
            first -= 1;
        }
        if last < zone_unit_end {
            last += 1;
        }

        // Bail out to full parse if any affected unit already carried errors.
        if self.units[first..last].iter().any(|u| !u.errors.is_empty()) {
            return None;
        }

        let window_start = if first > zone_unit_start {
            self.units[first].base_offset
        } else {
            zone_start_limit
        };
        let window_old_end = if last < zone_unit_end {
            self.units[last - 1].end()
        } else {
            zone_end_limit
        };

        if window_start > old_range.start || window_old_end < old_range.end {
            return None;
        }

        let window_new_end = shift_usize(window_old_end, byte_delta)?;
        if window_new_end < window_start || window_new_end > new_text.len() {
            return None;
        }
        if !new_text.is_char_boundary(window_start) || !new_text.is_char_boundary(window_new_end) {
            return None;
        }

        let enclosing_env = if self.has_document_env && in_body {
            Some("document")
        } else {
            None
        };
        let (new_units, window_errors) = parse_zone(
            new_text,
            window_start,
            window_new_end,
            in_body,
            enclosing_env,
        );

        // If the re-parsed window introduced errors that might affect outer nesting (or any
        // stray file error), fall back to a full parse so diagnostics and boundaries match.
        if !window_errors.is_empty() || new_units.iter().any(|u| !u.errors.is_empty()) {
            return None;
        }

        // Check boundary safety: when neighbors exist right before/after the window, ensure
        // the gap still cleanly separates blocks without merging across the window edge.
        if new_units.is_empty() && first > zone_unit_start && last < zone_unit_end {
            let prev_unit = &self.units[first - 1];
            let next_old = &self.units[last];
            let next_new_start = shift_usize(next_old.base_offset, byte_delta)?;
            if !can_be_separate_units(
                new_text,
                prev_unit.end(),
                next_new_start,
                prev_unit.block_kind,
                next_old.block_kind,
            ) {
                return None;
            }
        }
        if first > zone_unit_start {
            let prev_unit = &self.units[first - 1];
            if let Some(first_new) = new_units.first()
                && !can_be_separate_units(
                    new_text,
                    prev_unit.end(),
                    first_new.base_offset,
                    prev_unit.block_kind,
                    first_new.block_kind,
                )
            {
                return None;
            }
        }
        if last < zone_unit_end {
            let next_old = &self.units[last];
            let next_new_start = shift_usize(next_old.base_offset, byte_delta)?;
            if let Some(last_new) = new_units.last()
                && !can_be_separate_units(
                    new_text,
                    last_new.end(),
                    next_new_start,
                    last_new.block_kind,
                    next_old.block_kind,
                )
            {
                return None;
            }
        }

        // Splice units and shift trailing offsets in O(1) per unit.
        let mut updated_units =
            Vec::with_capacity(self.units.len() - (last - first) + new_units.len());
        updated_units.extend_from_slice(&self.units[..first]);
        updated_units.extend(new_units);
        for old_u in &self.units[last..] {
            let mut u = old_u.clone();
            u.base_offset = shift_usize(old_u.base_offset, byte_delta)?;
            updated_units.push(u);
        }

        let doc_begin_range = if edit_in_preamble {
            self.doc_begin_range
                .and_then(|r| shift_byte_range(r, byte_delta))
        } else {
            self.doc_begin_range
        };
        let doc_end_range = self
            .doc_end_range
            .and_then(|r| shift_byte_range(r, byte_delta));

        Some(Self {
            has_document_env: self.has_document_env,
            doc_begin_range,
            doc_end_range,
            units: updated_units,
            file_errors: Vec::new(),
        })
    }

    /// Extracts top-level [`ExtractedBlock`] entries matching the `tree-sitter` extractor contract.
    pub(crate) fn extract_blocks(&self, text: &str) -> Vec<ExtractedBlock> {
        let mut out = Vec::with_capacity(self.units.len());
        for unit in &self.units {
            let start = unit.base_offset;
            let end = unit.end();
            if unit.block_kind == RawBlockKind::Paragraph
                && let Some(slice) = text.get(start..end)
                && contains_blank_line(slice)
            {
                push_trimmed_block(
                    text,
                    start,
                    end,
                    RawBlockKind::Paragraph,
                    unit.in_document_body,
                    &mut out,
                );
                continue;
            }
            if let Ok(range) = ByteRange::new(start, end) {
                out.push(ExtractedBlock {
                    kind: unit.block_kind,
                    in_document_body: unit.in_document_body,
                    range,
                    content_hash: unit.content_hash,
                });
            }
        }
        split_paragraphs_on_blank_lines(text, out)
    }

    /// Converts all recorded CST errors into [`Diagnostic`] values with exact `line:col` locations.
    pub(crate) fn collect_diagnostics(&self, parsed: &ParsedFile) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        let mut seen: BTreeSet<(usize, u8)> = BTreeSet::new();

        for err in &self.file_errors {
            let offset = err.offset.min(parsed.text.len());
            if seen.insert((offset, diag_code_key(err.code))) {
                diags.push(make_syntax_diagnostic(
                    parsed,
                    offset,
                    err.code,
                    err.message.clone(),
                ));
            }
        }

        for unit in &self.units {
            for err in unit.errors.iter() {
                let abs = unit
                    .base_offset
                    .saturating_add(err.offset)
                    .min(parsed.text.len());
                if seen.insert((abs, diag_code_key(err.code))) {
                    diags.push(make_syntax_diagnostic(
                        parsed,
                        abs,
                        err.code,
                        err.message.clone(),
                    ));
                }
            }
        }

        diags
    }
}

fn diag_code_key(code: DiagnosticCode) -> u8 {
    match code {
        DiagnosticCode::SyntaxError => 0,
        DiagnosticCode::UnclosedGroup => 1,
        DiagnosticCode::UnclosedEnvironment => 2,
        DiagnosticCode::UnknownCommand => 3,
        DiagnosticCode::UnknownPackage => 4,
        DiagnosticCode::MacroRecursionLimit => 5,
        DiagnosticCode::MissingFile => 6,
        DiagnosticCode::MissingImage => 7,
        DiagnosticCode::UndefinedReference => 8,
        DiagnosticCode::InvalidUtf8 => 9,
        DiagnosticCode::LayoutWarning => 10,
        DiagnosticCode::OverfullVBox => 11,
        DiagnosticCode::Unsupported => 12,
    }
}

fn ranges_touch(a: &Range<usize>, b: ByteRange) -> bool {
    a.start <= b.end && b.start <= a.end
}

fn shift_byte_range(r: ByteRange, delta: isize) -> Option<ByteRange> {
    let s = shift_usize(r.start, delta)?;
    let e = shift_usize(r.end, delta)?;
    ByteRange::new(s, e).ok()
}

fn mentions_document_boundary(s: &str) -> bool {
    s.contains("\\begin{document}") || s.contains("\\end{document}")
}

fn can_be_separate_units(
    text: &str,
    prev_end: usize,
    next_start: usize,
    prev_kind: RawBlockKind,
    next_kind: RawBlockKind,
) -> bool {
    if prev_kind == RawBlockKind::Paragraph && next_kind == RawBlockKind::Paragraph {
        // Two paragraphs must still be separated by a blank line.
        return crate::parser::has_blank_line_between(text, prev_end, next_start);
    }
    true
}

// ---------------------------------------------------------------------------
// Document boundary pre-scan (skips comments and verbatim environments)
// ---------------------------------------------------------------------------

enum DocBounds {
    None,
    Found {
        begin_range: ByteRange,
        end_range: Option<ByteRange>,
    },
}

fn find_document_boundaries(text: &str) -> DocBounds {
    let mut pos = 0usize;
    let mut doc_begin: Option<ByteRange> = None;

    while pos < text.len() {
        let Some(rest) = text.get(pos..) else {
            break;
        };
        let Some(b) = rest.as_bytes().first().copied() else {
            break;
        };
        match b {
            b'%' => {
                pos += skip_comment_len(rest);
            }
            b'\\' => {
                if let Some((env_name, tag_len)) = match_env_tag(rest, "\\begin") {
                    if env_name == "document" && doc_begin.is_none() {
                        if let Ok(r) = ByteRange::new(pos, pos + tag_len) {
                            doc_begin = Some(r);
                        }
                        pos += tag_len;
                        continue;
                    }
                    if is_verbatim_env(env_name) {
                        pos += tag_len;
                        let (_, after_verbatim) = scan_verbatim_end(&text[pos..], env_name);
                        pos += after_verbatim;
                        continue;
                    }
                    pos += tag_len;
                } else if let Some((env_name, tag_len)) = match_env_tag(rest, "\\end") {
                    if env_name == "document"
                        && let Some(begin_range) = doc_begin
                    {
                        let end_range = ByteRange::new(pos, pos + tag_len).ok();
                        return DocBounds::Found {
                            begin_range,
                            end_range,
                        };
                    }
                    pos += tag_len;
                } else {
                    pos += command_token_len(rest);
                }
            }
            _ => {
                let Some(ch) = rest.chars().next() else {
                    break;
                };
                pos += ch.len_utf8();
            }
        }
    }

    match doc_begin {
        Some(begin_range) => DocBounds::Found {
            begin_range,
            end_range: None,
        },
        None => DocBounds::None,
    }
}

// ---------------------------------------------------------------------------
// Zone parser producing Vec<CstUnit>
// ---------------------------------------------------------------------------

struct ParserCursor<'a> {
    src: &'a str,
    end: usize,
    pos: usize,
    errors: Vec<CstError>,
    /// Tracks whether an unclosed construct hit a blank line or enclosing `\end{...}`
    /// boundary so nested unclosed constructs rewind cleanly in O(N) time.
    hit_boundary: bool,
}

impl<'a> ParserCursor<'a> {
    fn new(src: &'a str, start: usize, end: usize) -> Self {
        Self {
            src,
            end: end.min(src.len()),
            pos: start.min(src.len()),
            errors: Vec::new(),
            hit_boundary: false,
        }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..self.end).unwrap_or("")
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.end
    }

    fn peek_byte(&self) -> Option<u8> {
        self.rest().as_bytes().first().copied()
    }

    fn skip_inline_ws(&mut self) {
        while let Some(b) = self.peek_byte() {
            if b == b' ' || b == b'\t' || b == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            let rest = self.rest();
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.pos += 1;
                }
                b'%' => {
                    self.pos += skip_comment_len(rest);
                }
                _ => break,
            }
        }
    }

    fn push_error(&mut self, offset: usize, code: DiagnosticCode, message: String) {
        self.errors.push(CstError {
            offset,
            code,
            message,
        });
    }

    /// Parses a mandatory `{...}` group if positioned at `{`.
    /// Returns `(node, closed_cleanly)` with offsets absolute to `self.src`.
    fn parse_curly_group(
        &mut self,
        enclosing_envs: &[&'a str],
        stop_at_blank_line: bool,
    ) -> (CstNode, bool) {
        let start = self.pos;
        if self.peek_byte() != Some(b'{') {
            return (CstNode::leaf(CstNodeKind::CurlyGroup, start, start), false);
        }
        self.pos += 1;
        let mut children = Vec::new();
        let mut first_blank_line: Option<usize> = None;

        while !self.is_eof() {
            let rest = self.rest();
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'}' => {
                    self.pos += 1;
                    return (
                        CstNode::branch(CstNodeKind::CurlyGroup, start, self.pos, children),
                        true,
                    );
                }
                b'{' => {
                    let (child, closed) =
                        self.parse_curly_group(enclosing_envs, stop_at_blank_line);
                    children.push(child);
                    if !closed && self.hit_boundary {
                        self.push_error(
                            start,
                            DiagnosticCode::UnclosedGroup,
                            "unclosed `{` brace group".to_owned(),
                        );
                        return (
                            CstNode::branch(CstNodeKind::Error, start, self.pos, children),
                            false,
                        );
                    }
                }
                b'%' => {
                    let len = skip_comment_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'\n' => {
                    if let Some(after_blank) = match_blank_line_at(rest) {
                        if stop_at_blank_line {
                            self.hit_boundary = true;
                            self.push_error(
                                start,
                                DiagnosticCode::UnclosedGroup,
                                "unclosed `{` brace group".to_owned(),
                            );
                            return (
                                CstNode::branch(CstNodeKind::Error, start, self.pos, children),
                                false,
                            );
                        }
                        if first_blank_line.is_none() {
                            first_blank_line = Some(self.pos);
                        }
                        children.push(CstNode::leaf(
                            CstNodeKind::ParagraphBreak,
                            self.pos,
                            self.pos + after_blank,
                        ));
                        self.pos += after_blank;
                    } else {
                        self.pos += 1;
                    }
                }
                b'$' => {
                    if rest.starts_with("$$") {
                        children.push(self.parse_display_math_dollars(enclosing_envs));
                    } else {
                        children.push(self.parse_inline_math_dollar(enclosing_envs));
                    }
                    if self.hit_boundary {
                        self.push_error(
                            start,
                            DiagnosticCode::UnclosedGroup,
                            "unclosed `{` brace group".to_owned(),
                        );
                        return (
                            CstNode::branch(CstNodeKind::Error, start, self.pos, children),
                            false,
                        );
                    }
                }
                b'\\' => {
                    if let Some((end_name, _)) = match_env_tag(rest, "\\end")
                        && enclosing_envs.contains(&end_name)
                    {
                        self.hit_boundary = true;
                        self.push_error(
                            start,
                            DiagnosticCode::UnclosedGroup,
                            "unclosed `{` brace group".to_owned(),
                        );
                        return (
                            CstNode::branch(CstNodeKind::Error, start, self.pos, children),
                            false,
                        );
                    }
                    if rest.starts_with("\\(") {
                        children.push(self.parse_inline_math_paren(enclosing_envs));
                    } else if rest.starts_with("\\[") {
                        children.push(self.parse_display_math_bracket(enclosing_envs));
                    } else if let Some((_, len)) = rest
                        .strip_prefix("\\verb")
                        .and_then(crate::text::verb_argument)
                    {
                        let end = self.pos + "\\verb".len() + len;
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, end));
                        self.pos = end;
                    } else if rest.starts_with("\\\\") {
                        children.push(CstNode::leaf(CstNodeKind::RowSep, self.pos, self.pos + 2));
                        self.pos += 2;
                    } else if let Some((env_name, _)) = match_env_tag(rest, "\\begin") {
                        children.push(self.parse_environment(env_name, enclosing_envs));
                    } else {
                        let len = command_token_len(rest);
                        children.push(CstNode::leaf(
                            CstNodeKind::Command,
                            self.pos,
                            self.pos + len,
                        ));
                        self.pos += len;
                    }
                    if self.hit_boundary {
                        self.push_error(
                            start,
                            DiagnosticCode::UnclosedGroup,
                            "unclosed `{` brace group".to_owned(),
                        );
                        return (
                            CstNode::branch(CstNodeKind::Error, start, self.pos, children),
                            false,
                        );
                    }
                }
                b'&' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::TableCellSep,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'[' => {
                    if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                        children.push(bg);
                    } else {
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, self.pos + 1));
                        self.pos += 1;
                    }
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }

        // Hit EOF without closing `}`. Rewind to first blank line if one occurred so
        // surrounding valid blocks are parsed cleanly.
        if let Some(bl) = first_blank_line {
            self.pos = bl;
            self.hit_boundary = true;
            children.retain(|c| c.end <= bl);
        }
        self.push_error(
            start,
            DiagnosticCode::UnclosedGroup,
            "unclosed `{` brace group".to_owned(),
        );
        (
            CstNode::branch(CstNodeKind::Error, start, self.pos, children),
            false,
        )
    }

    /// Parses an optional `[...]` group ONLY if a matching `]` appears before a blank line,
    /// closing `}`, enclosing `\end{...}`, or EOF. Never emits false errors on literal `[`
    /// such as half-open math intervals `$[0, 1)$`.
    fn try_parse_bracket_group(&mut self, enclosing_envs: &[&'a str]) -> Option<CstNode> {
        if self.peek_byte() != Some(b'[') {
            return None;
        }
        let start = self.pos;
        let scan = self.rest();
        let mut idx = 1usize;
        let mut depth = 1usize;

        while idx < scan.len() {
            let tail = &scan[idx..];
            let b = tail.as_bytes()[0];
            match b {
                b'\\' => {
                    if let Some((end_name, _)) = match_env_tag(tail, "\\end")
                        && enclosing_envs.contains(&end_name)
                    {
                        return None;
                    }
                    idx += command_token_len(tail);
                }
                b'%' => {
                    idx += skip_comment_len(tail);
                }
                b'\n' => {
                    if match_blank_line_at(tail).is_some() {
                        return None;
                    }
                    idx += 1;
                }
                b'{' => {
                    let end_brace = find_matching_brace(tail)?;
                    idx += end_brace;
                }
                b'}' => {
                    return None;
                }
                b'[' => {
                    depth += 1;
                    idx += 1;
                }
                b']' => {
                    depth -= 1;
                    idx += 1;
                    if depth == 0 {
                        let end = start + idx;
                        let inner_node = CstNode::leaf(CstNodeKind::Text, start + 1, end - 1);
                        self.pos = end;
                        return Some(CstNode::branch(
                            CstNodeKind::BracketGroup,
                            start,
                            end,
                            vec![inner_node],
                        ));
                    }
                }
                _ => {
                    let ch = tail.chars().next()?;
                    idx += ch.len_utf8();
                }
            }
        }
        None
    }

    fn parse_inline_math_dollar(&mut self, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        self.pos += 1; // opening `$`
        let mut children = Vec::new();

        while !self.is_eof() {
            let rest = self.rest();
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'$' => {
                    self.pos += 1;
                    return CstNode::branch(CstNodeKind::InlineMath, start, self.pos, children);
                }
                b'%' => {
                    let len = skip_comment_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'\n' => {
                    if match_blank_line_at(rest).is_some() {
                        self.hit_boundary = true;
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `$`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                    self.pos += 1;
                }
                b'\\' => {
                    if let Some((end_name, _)) = match_env_tag(rest, "\\end")
                        && enclosing_envs.contains(&end_name)
                    {
                        self.hit_boundary = true;
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `$`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                    let len = command_token_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Command,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'&' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::TableCellSep,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'{' => {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                    if self.hit_boundary {
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `$`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }

        self.push_error(
            start,
            DiagnosticCode::SyntaxError,
            "unclosed inline math `$`".to_owned(),
        );
        CstNode::branch(CstNodeKind::Error, start, self.pos, children)
    }

    fn parse_inline_math_paren(&mut self, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        self.pos += 2; // `\(`
        let mut children = Vec::new();

        while !self.is_eof() {
            let rest = self.rest();
            if rest.starts_with("\\)") {
                self.pos += 2;
                return CstNode::branch(CstNodeKind::InlineMath, start, self.pos, children);
            }
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'%' => {
                    let len = skip_comment_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'\n' => {
                    if match_blank_line_at(rest).is_some() {
                        self.hit_boundary = true;
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `\\(`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                    self.pos += 1;
                }
                b'\\' => {
                    if let Some((end_name, _)) = match_env_tag(rest, "\\end")
                        && enclosing_envs.contains(&end_name)
                    {
                        self.hit_boundary = true;
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `\\(`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                    let len = command_token_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Command,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'{' => {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                    if self.hit_boundary {
                        self.push_error(
                            start,
                            DiagnosticCode::SyntaxError,
                            "unclosed inline math `\\(`".to_owned(),
                        );
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }

        self.push_error(
            start,
            DiagnosticCode::SyntaxError,
            "unclosed inline math `\\(`".to_owned(),
        );
        CstNode::branch(CstNodeKind::Error, start, self.pos, children)
    }

    fn parse_display_math_dollars(&mut self, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        self.pos += 2; // `$$`
        self.parse_display_math_body(start, "$$", "unclosed display math `$$`", enclosing_envs)
    }

    fn parse_display_math_bracket(&mut self, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        self.pos += 2; // `\[`
        self.parse_display_math_body(start, "\\]", "unclosed display math `\\[`", enclosing_envs)
    }

    fn parse_display_math_body(
        &mut self,
        start: usize,
        close_delim: &str,
        err_msg: &str,
        enclosing_envs: &[&'a str],
    ) -> CstNode {
        let mut children = Vec::new();
        let mut first_blank_line: Option<usize> = None;

        while !self.is_eof() {
            let rest = self.rest();
            if rest.starts_with(close_delim) {
                self.pos += close_delim.len();
                return CstNode::branch(CstNodeKind::DisplayMath, start, self.pos, children);
            }
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'%' => {
                    let len = skip_comment_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'\n' => {
                    if let Some(after_blank) = match_blank_line_at(rest) {
                        if first_blank_line.is_none() {
                            first_blank_line = Some(self.pos);
                        }
                        children.push(CstNode::leaf(
                            CstNodeKind::ParagraphBreak,
                            self.pos,
                            self.pos + after_blank,
                        ));
                        self.pos += after_blank;
                    } else {
                        self.pos += 1;
                    }
                }
                b'\\' => {
                    if let Some((end_name, _)) = match_env_tag(rest, "\\end")
                        && enclosing_envs.contains(&end_name)
                    {
                        if let Some(bl) = first_blank_line {
                            self.pos = bl;
                            children.retain(|c| c.end <= bl);
                        }
                        self.hit_boundary = true;
                        self.push_error(start, DiagnosticCode::SyntaxError, err_msg.to_owned());
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                    if rest.starts_with("\\\\") {
                        children.push(CstNode::leaf(CstNodeKind::RowSep, self.pos, self.pos + 2));
                        self.pos += 2;
                    } else {
                        let len = command_token_len(rest);
                        children.push(CstNode::leaf(
                            CstNodeKind::Command,
                            self.pos,
                            self.pos + len,
                        ));
                        self.pos += len;
                    }
                }
                b'&' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::TableCellSep,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'{' => {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, false);
                    children.push(cg);
                    if self.hit_boundary {
                        self.push_error(start, DiagnosticCode::SyntaxError, err_msg.to_owned());
                        return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                    }
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }

        if let Some(bl) = first_blank_line {
            self.pos = bl;
            self.hit_boundary = true;
            children.retain(|c| c.end <= bl);
        }
        self.push_error(start, DiagnosticCode::SyntaxError, err_msg.to_owned());
        CstNode::branch(CstNodeKind::Error, start, self.pos, children)
    }

    fn parse_environment(&mut self, env_name: &'a str, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        let rest = self.rest();
        let Some((_, tag_len)) = match_env_tag(rest, "\\begin") else {
            let len = command_token_len(rest);
            self.pos += len;
            return CstNode::leaf(CstNodeKind::Command, start, self.pos);
        };
        let mut children = Vec::new();
        children.push(CstNode::leaf(CstNodeKind::BeginTag, start, start + tag_len));
        self.pos += tag_len;

        // Raw verbatim environments skip brace/math/comment parsing completely.
        if is_verbatim_env(env_name) {
            let body_start = self.pos;
            let (end_tag_opt, consumed) = scan_verbatim_end(self.rest(), env_name);
            if let Some((body_rel_end, end_len)) = end_tag_opt {
                if body_rel_end > 0 {
                    children.push(CstNode::leaf(
                        CstNodeKind::VerbatimBody,
                        body_start,
                        body_start + body_rel_end,
                    ));
                }
                let end_start = body_start + body_rel_end;
                children.push(CstNode::leaf(
                    CstNodeKind::EndTag,
                    end_start,
                    end_start + end_len,
                ));
                self.pos = body_start + consumed;
                return CstNode::branch(CstNodeKind::Environment, start, self.pos, children);
            }
            if consumed > 0 {
                children.push(CstNode::leaf(
                    CstNodeKind::VerbatimBody,
                    body_start,
                    body_start + consumed,
                ));
            }
            self.pos = body_start + consumed;
            self.push_error(
                start,
                DiagnosticCode::UnclosedEnvironment,
                format!("unclosed environment `{env_name}`"),
            );
            return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
        }

        let is_math = is_math_env(env_name);
        let mut inner_stack = Vec::with_capacity(enclosing_envs.len() + 1);
        inner_stack.extend_from_slice(enclosing_envs);
        inner_stack.push(env_name);
        let mut first_blank_line: Option<usize> = None;

        while !self.is_eof() {
            let cur = self.rest();
            let Some(b) = cur.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'\\' => {
                    if let Some((end_name, end_len)) = match_env_tag(cur, "\\end") {
                        if end_name == env_name {
                            children.push(CstNode::leaf(
                                CstNodeKind::EndTag,
                                self.pos,
                                self.pos + end_len,
                            ));
                            self.pos += end_len;
                            let kind = if is_math {
                                CstNodeKind::DisplayMath
                            } else {
                                CstNodeKind::Environment
                            };
                            return CstNode::branch(kind, start, self.pos, children);
                        }
                        if enclosing_envs.contains(&end_name) {
                            // Do NOT consume outer `\end{...}` (e.g. `\end{document}`).
                            if is_math && let Some(bl) = first_blank_line {
                                self.pos = bl;
                                children.retain(|c| c.end <= bl);
                            }
                            self.push_error(
                                start,
                                DiagnosticCode::UnclosedEnvironment,
                                format!("unclosed environment `{env_name}`"),
                            );
                            return CstNode::branch(CstNodeKind::Error, start, self.pos, children);
                        }
                        // Unknown/mismatched `\end{other}`: emit diagnostic and consume it.
                        self.push_error(
                            self.pos,
                            DiagnosticCode::UnclosedEnvironment,
                            format!(
                                "mismatched `\\end{{{end_name}}}` inside environment `{env_name}`"
                            ),
                        );
                        children.push(CstNode::leaf(
                            CstNodeKind::Error,
                            self.pos,
                            self.pos + end_len,
                        ));
                        self.pos += end_len;
                    } else if let Some((nested_name, _)) = match_env_tag(cur, "\\begin") {
                        children.push(self.parse_environment(nested_name, &inner_stack));
                        self.hit_boundary = false;
                    } else if let Some((_, len)) = cur
                        .strip_prefix("\\verb")
                        .and_then(crate::text::verb_argument)
                    {
                        let end = self.pos + "\\verb".len() + len;
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, end));
                        self.pos = end;
                    } else if cur.starts_with("\\\\") {
                        children.push(CstNode::leaf(CstNodeKind::RowSep, self.pos, self.pos + 2));
                        self.pos += 2;
                    } else if cur.starts_with("\\(") {
                        children.push(self.parse_inline_math_paren(&inner_stack));
                        self.hit_boundary = false;
                    } else if cur.starts_with("\\[") {
                        children.push(self.parse_display_math_bracket(&inner_stack));
                        self.hit_boundary = false;
                    } else {
                        let len = command_token_len(cur);
                        children.push(CstNode::leaf(
                            CstNodeKind::Command,
                            self.pos,
                            self.pos + len,
                        ));
                        self.pos += len;
                    }
                }
                b'%' => {
                    let len = skip_comment_len(cur);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'{' => {
                    let (cg, _) = self.parse_curly_group(&inner_stack, false);
                    children.push(cg);
                    self.hit_boundary = false;
                }
                b'}' => {
                    self.push_error(
                        self.pos,
                        DiagnosticCode::SyntaxError,
                        "unexpected closing brace `}`".to_owned(),
                    );
                    children.push(CstNode::leaf(CstNodeKind::Error, self.pos, self.pos + 1));
                    self.pos += 1;
                }
                b'$' => {
                    if cur.starts_with("$$") {
                        children.push(self.parse_display_math_dollars(&inner_stack));
                    } else {
                        children.push(self.parse_inline_math_dollar(&inner_stack));
                    }
                    self.hit_boundary = false;
                }
                b'&' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::TableCellSep,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'[' => {
                    if let Some(bg) = self.try_parse_bracket_group(&inner_stack) {
                        children.push(bg);
                    } else {
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, self.pos + 1));
                        self.pos += 1;
                    }
                }
                b'\n' => {
                    if let Some(after_blank) = match_blank_line_at(cur) {
                        if is_math && first_blank_line.is_none() {
                            first_blank_line = Some(self.pos);
                        }
                        children.push(CstNode::leaf(
                            CstNodeKind::ParagraphBreak,
                            self.pos,
                            self.pos + after_blank,
                        ));
                        self.pos += after_blank;
                    } else {
                        self.pos += 1;
                    }
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }

        if is_math && let Some(bl) = first_blank_line {
            self.pos = bl;
            children.retain(|c| c.end <= bl);
        }
        self.push_error(
            start,
            DiagnosticCode::UnclosedEnvironment,
            format!("unclosed environment `{env_name}`"),
        );
        CstNode::branch(CstNodeKind::Error, start, self.pos, children)
    }

    fn parse_command_with_args(&mut self, cmd_name: &str, enclosing_envs: &[&'a str]) -> CstNode {
        let start = self.pos;
        let cmd_len = cmd_name.len();
        let mut children = Vec::new();
        children.push(CstNode::leaf(CstNodeKind::Command, start, start + cmd_len));
        self.pos += cmd_len;

        match cmd_name {
            "\\newcommand" | "\\renewcommand" | "\\providecommand" | "\\newcommand*"
            | "\\renewcommand*" | "\\providecommand*" => {
                self.skip_inline_ws();
                // Name: `{cmd}` or `\cmd`
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                } else if self.peek_byte() == Some(b'\\') {
                    let len = command_token_len(self.rest());
                    children.push(CstNode::leaf(
                        CstNodeKind::Command,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                // Up to two optional `[...]` arguments (`[argc][default]`).
                for _ in 0..2 {
                    self.skip_inline_ws();
                    if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                        children.push(bg);
                    } else {
                        break;
                    }
                }
                // Mandatory body `{...}`.
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                }
            }
            "\\newenvironment"
            | "\\renewenvironment"
            | "\\newenvironment*"
            | "\\renewenvironment*" => {
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                }
                for _ in 0..2 {
                    self.skip_inline_ws();
                    if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                        children.push(bg);
                    } else {
                        break;
                    }
                }
                for _ in 0..2 {
                    self.skip_inline_ws();
                    if self.peek_byte() == Some(b'{') {
                        let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                        children.push(cg);
                    }
                }
            }
            "\\definecolor" => {
                for _ in 0..3 {
                    self.skip_inline_ws();
                    if self.peek_byte() == Some(b'{') {
                        let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                        children.push(cg);
                    }
                }
            }
            "\\def" => {
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'\\') {
                    let len = command_token_len(self.rest());
                    children.push(CstNode::leaf(
                        CstNodeKind::Command,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                while matches!(self.peek_byte(), Some(b'#' | b'0'..=b'9' | b' ' | b'\t')) {
                    self.pos += 1;
                }
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                }
            }
            "\\let" => {
                for _ in 0..2 {
                    self.skip_inline_ws();
                    if self.peek_byte() == Some(b'\\') {
                        let len = command_token_len(self.rest());
                        children.push(CstNode::leaf(
                            CstNodeKind::Command,
                            self.pos,
                            self.pos + len,
                        ));
                        self.pos += len;
                    } else if self.peek_byte() == Some(b'=') {
                        self.pos += 1;
                        self.skip_inline_ws();
                        if self.peek_byte() == Some(b'\\') {
                            let len = command_token_len(self.rest());
                            children.push(CstNode::leaf(
                                CstNodeKind::Command,
                                self.pos,
                                self.pos + len,
                            ));
                            self.pos += len;
                        }
                    }
                }
            }
            "\\setlength" => {
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                } else if self.peek_byte() == Some(b'\\') {
                    let len = command_token_len(self.rest());
                    children.push(CstNode::leaf(
                        CstNodeKind::Command,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                }
            }
            "\\maketitle" | "\\tableofcontents" | "\\onecolumn" | "\\balance" => {}
            "\\newpage" | "\\clearpage" | "\\pagebreak" | "\\twocolumn" => {
                self.skip_inline_ws();
                if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                    children.push(bg);
                }
            }
            // Commands with optional `[...]` and mandatory `{...}` (documentclass, usepackage,
            // sectioning, title, author, date, geometry, input, include).
            _ => {
                self.skip_inline_ws();
                if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                    children.push(bg);
                }
                self.skip_inline_ws();
                if self.peek_byte() == Some(b'{') {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                }
            }
        }

        let end = children.last().map_or(self.pos, |c| c.end);
        CstNode::branch(CstNodeKind::Command, start, end, children)
    }

    fn parse_paragraph(&mut self, enclosing_envs: &[&'a str]) -> Vec<CstNode> {
        let mut children = Vec::new();
        while !self.is_eof() {
            let rest = self.rest();
            let Some(b) = rest.as_bytes().first().copied() else {
                break;
            };
            match b {
                b'\n' => {
                    if match_blank_line_at(rest).is_some() {
                        break;
                    }
                    self.pos += 1;
                }
                b'%' => {
                    let len = skip_comment_len(rest);
                    children.push(CstNode::leaf(
                        CstNodeKind::Comment,
                        self.pos,
                        self.pos + len,
                    ));
                    self.pos += len;
                }
                b'\\' => {
                    if rest.starts_with("\\[") {
                        break;
                    }
                    if match_env_tag(rest, "\\begin").is_some() {
                        break;
                    }
                    if let Some((end_name, end_len)) = match_env_tag(rest, "\\end") {
                        if enclosing_envs.contains(&end_name) {
                            break;
                        }
                        self.push_error(
                            self.pos,
                            DiagnosticCode::UnclosedEnvironment,
                            format!("unexpected `\\end{{{end_name}}}` with no matching `\\begin`"),
                        );
                        children.push(CstNode::leaf(
                            CstNodeKind::Error,
                            self.pos,
                            self.pos + end_len,
                        ));
                        self.pos += end_len;
                        continue;
                    }
                    let cmd = command_token_slice(rest);
                    if is_heading_command(cmd)
                        || is_preamble_command(cmd)
                        || is_standalone_command(cmd)
                    {
                        break;
                    }
                    if rest.starts_with("\\(") {
                        children.push(self.parse_inline_math_paren(enclosing_envs));
                        if self.hit_boundary {
                            break;
                        }
                    } else if let Some((_, len)) = rest
                        .strip_prefix("\\verb")
                        .and_then(crate::text::verb_argument)
                    {
                        let end = self.pos + "\\verb".len() + len;
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, end));
                        self.pos = end;
                    } else if rest.starts_with("\\\\") {
                        children.push(CstNode::leaf(CstNodeKind::RowSep, self.pos, self.pos + 2));
                        self.pos += 2;
                    } else {
                        children.push(CstNode::leaf(
                            CstNodeKind::Command,
                            self.pos,
                            self.pos + cmd.len(),
                        ));
                        self.pos += cmd.len();
                    }
                }
                b'$' => {
                    if rest.starts_with("$$") {
                        break;
                    }
                    children.push(self.parse_inline_math_dollar(enclosing_envs));
                    if self.hit_boundary {
                        break;
                    }
                }
                b'{' => {
                    let (cg, _) = self.parse_curly_group(enclosing_envs, true);
                    children.push(cg);
                    if self.hit_boundary {
                        break;
                    }
                }
                b'}' => {
                    self.push_error(
                        self.pos,
                        DiagnosticCode::SyntaxError,
                        "unexpected closing brace `}`".to_owned(),
                    );
                    children.push(CstNode::leaf(CstNodeKind::Error, self.pos, self.pos + 1));
                    self.pos += 1;
                }
                b'[' => {
                    if let Some(bg) = self.try_parse_bracket_group(enclosing_envs) {
                        children.push(bg);
                    } else {
                        children.push(CstNode::leaf(CstNodeKind::Text, self.pos, self.pos + 1));
                        self.pos += 1;
                    }
                }
                b'&' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::TableCellSep,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'^' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Superscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                b'_' => {
                    children.push(CstNode::leaf(
                        CstNodeKind::Subscript,
                        self.pos,
                        self.pos + 1,
                    ));
                    self.pos += 1;
                }
                _ => {
                    let tstart = self.pos;
                    self.advance_plain_text_run();
                    children.push(CstNode::leaf(CstNodeKind::Text, tstart, self.pos));
                }
            }
        }
        children
    }

    fn advance_plain_text_run(&mut self) {
        let rest = self.rest();
        let mut idx = 0usize;
        while idx < rest.len() {
            let b = rest.as_bytes()[idx];
            if matches!(
                b,
                b'\\' | b'%' | b'{' | b'}' | b'[' | b'$' | b'&' | b'^' | b'_' | b'\n'
            ) {
                break;
            }
            if b.is_ascii() {
                idx += 1;
            } else if let Some(ch) = rest[idx..].chars().next() {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        if idx == 0
            && !self.is_eof()
            && let Some(ch) = rest.chars().next()
        {
            idx = ch.len_utf8();
        }
        self.pos += idx;
    }
}

fn parse_zone<'a>(
    text: &'a str,
    start: usize,
    end: usize,
    in_document_body: bool,
    enclosing_env: Option<&'a str>,
) -> (Vec<CstUnit>, Vec<CstError>) {
    let mut cursor = ParserCursor::new(text, start, end);
    let mut units = Vec::new();
    let mut file_errors = Vec::new();
    let enclosing_slice: &[&'a str] = match enclosing_env {
        Some(ref e) => std::slice::from_ref(e),
        None => &[],
    };

    while !cursor.is_eof() {
        cursor.skip_ws_and_comments();
        if cursor.is_eof() {
            break;
        }
        cursor.hit_boundary = false;
        let unit_start = cursor.pos;
        let rest = cursor.rest();

        let (block_kind, node_opt, children_opt) = if rest.starts_with("$$") {
            let node = cursor.parse_display_math_dollars(enclosing_slice);
            (RawBlockKind::DisplayMath, Some(node), None)
        } else if rest.starts_with("\\[") {
            let node = cursor.parse_display_math_bracket(enclosing_slice);
            (RawBlockKind::DisplayMath, Some(node), None)
        } else if let Some((env_name, _)) = match_env_tag(rest, "\\begin") {
            let kind = if is_math_env(env_name) {
                RawBlockKind::DisplayMath
            } else {
                RawBlockKind::Environment
            };
            let node = cursor.parse_environment(env_name, enclosing_slice);
            (kind, Some(node), None)
        } else if let Some((end_name, end_len)) = match_env_tag(rest, "\\end") {
            cursor.push_error(
                unit_start,
                DiagnosticCode::UnclosedEnvironment,
                format!("unexpected `\\end{{{end_name}}}` with no matching `\\begin`"),
            );
            cursor.pos += end_len;
            file_errors.append(&mut cursor.errors);
            continue;
        } else if rest.starts_with('\\') {
            let cmd = command_token_slice(rest);
            if is_heading_command(cmd) {
                let node = cursor.parse_command_with_args(cmd, enclosing_slice);
                (RawBlockKind::Heading, Some(node), None)
            } else if is_preamble_command(cmd) {
                let node = cursor.parse_command_with_args(cmd, enclosing_slice);
                (RawBlockKind::Preamble, Some(node), None)
            } else if is_standalone_command(cmd) {
                let node = cursor.parse_command_with_args(cmd, enclosing_slice);
                (RawBlockKind::Command, Some(node), None)
            } else {
                let children = cursor.parse_paragraph(enclosing_slice);
                (RawBlockKind::Paragraph, None, Some(children))
            }
        } else {
            let children = cursor.parse_paragraph(enclosing_slice);
            (RawBlockKind::Paragraph, None, Some(children))
        };

        let unit_raw_end = cursor.pos;
        let errs = std::mem::take(&mut cursor.errors);

        if let Some(unit) = build_unit(
            text,
            unit_start,
            unit_raw_end,
            block_kind,
            in_document_body,
            node_opt,
            children_opt,
            errs,
            &mut file_errors,
        ) {
            units.push(unit);
        }
    }

    (units, file_errors)
}

#[allow(clippy::too_many_arguments)]
fn build_unit(
    text: &str,
    raw_start: usize,
    raw_end: usize,
    block_kind: RawBlockKind,
    in_document_body: bool,
    node_opt: Option<CstNode>,
    children_opt: Option<Vec<CstNode>>,
    mut errs: Vec<CstError>,
    file_errors: &mut Vec<CstError>,
) -> Option<CstUnit> {
    let raw_start = raw_start.min(text.len());
    let raw_end = raw_end.min(text.len());
    if raw_start >= raw_end {
        file_errors.extend(errs);
        return None;
    }
    let slice = text.get(raw_start..raw_end)?;
    let lead = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        file_errors.extend(errs);
        return None;
    }
    let base_offset = raw_start + lead;
    let len = trimmed.len();
    let content_hash = *blake3::hash(trimmed.as_bytes()).as_bytes();

    let mut root = match (node_opt, children_opt) {
        (Some(mut node), _) => {
            retarget_node(&mut node, base_offset, len);
            CstNode::branch(CstNodeKind::Document, 0, len, vec![node])
        }
        (None, Some(mut children)) => {
            for c in &mut children {
                retarget_node(c, base_offset, len);
            }
            CstNode::branch(CstNodeKind::Document, 0, len, children)
        }
        (None, None) => CstNode::leaf(CstNodeKind::Document, 0, len),
    };
    root.end = len;

    for e in &mut errs {
        e.offset = e.offset.saturating_sub(base_offset).min(len);
    }

    Some(CstUnit {
        base_offset,
        len,
        in_document_body,
        block_kind,
        content_hash,
        node: Arc::new(root),
        errors: Arc::from(errs),
    })
}

fn retarget_node(node: &mut CstNode, base_offset: usize, max_len: usize) {
    node.start = node.start.saturating_sub(base_offset).min(max_len);
    node.end = node.end.saturating_sub(base_offset).min(max_len);
    if node.end < node.start {
        node.end = node.start;
    }
    for child in &mut node.children {
        retarget_node(child, base_offset, max_len);
    }
}

// ---------------------------------------------------------------------------
// Lexing helpers
// ---------------------------------------------------------------------------

fn skip_comment_len(rest: &str) -> usize {
    rest.find('\n').map_or(rest.len(), |nl| nl + 1)
}

/// Returns the byte length of a LaTeX command token starting at `rest` (assuming `rest` starts
/// with `\`).
fn command_token_len(rest: &str) -> usize {
    let bytes = rest.as_bytes();
    if bytes.is_empty() || bytes[0] != b'\\' {
        return 0;
    }
    if bytes.len() == 1 {
        return 1;
    }
    let second = bytes[1];
    if second.is_ascii_alphabetic() {
        let mut idx = 2usize;
        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'*' {
            idx += 1;
        }
        idx
    } else if second.is_ascii() {
        2
    } else if let Some(ch) = rest[1..].chars().next() {
        1 + ch.len_utf8()
    } else {
        1
    }
}

fn command_token_slice(rest: &str) -> &str {
    let len = command_token_len(rest);
    rest.get(..len).unwrap_or("")
}

/// Matches `\begin{name}` or `\end{name}` at the start of `rest`, returning `(name, tag_len)`.
fn match_env_tag<'a>(rest: &'a str, kw: &str) -> Option<(&'a str, usize)> {
    let after_kw = rest.strip_prefix(kw)?;
    // Avoid matching `\beginning` or `\endif`.
    if after_kw
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'*')
    {
        return None;
    }
    let ws_len = after_kw.len() - after_kw.trim_start_matches([' ', '\t']).len();
    let brace_start = after_kw.get(ws_len..)?;
    if !brace_start.starts_with('{') {
        return None;
    }
    let close_rel = brace_start[1..].find('}')?;
    let inner = &brace_start[1..1 + close_rel];
    // Reject newlines or nested braces inside environment name.
    if inner.contains('\n') || inner.contains('{') || inner.contains('\\') {
        return None;
    }
    let name = inner.trim();
    if name.is_empty() {
        return None;
    }
    let tag_len = kw.len() + ws_len + 1 + close_rel + 1;
    Some((name, tag_len))
}

/// Scans forward from `body` for `\end{env_name}`.
/// Returns `(Some((body_rel_end, end_tag_len)), total_consumed)` when found,
/// or `(None, body.len())` when EOF is reached first.
fn scan_verbatim_end(body: &str, env_name: &str) -> (Option<(usize, usize)>, usize) {
    let mut search_from = 0usize;
    while let Some(rel) = body[search_from..].find("\\end") {
        let pos = search_from + rel;
        if let Some((found, tag_len)) = match_env_tag(&body[pos..], "\\end")
            && found == env_name
        {
            return (Some((pos, tag_len)), pos + tag_len);
        }
        search_from = pos + 4;
    }
    (None, body.len())
}

/// Checks whether `rest` (positioned at `\n`) begins a blank line (at least one more `\n`
/// with only horizontal whitespace in between). Returns bytes up to the start of the line
/// immediately following the blank line(s).
fn match_blank_line_at(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'\n') {
        return None;
    }
    let mut idx = 1usize;
    let mut found_blank = false;
    let mut last_nl_end = 1usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' | b'\t' | b'\r' => idx += 1,
            b'\n' => {
                found_blank = true;
                idx += 1;
                last_nl_end = idx;
            }
            _ => break,
        }
    }
    if found_blank { Some(last_nl_end) } else { None }
}

/// Scans forward from `rest` (starting at `{`) for the matching `}`, stopping at blank lines.
fn find_matching_brace(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut idx = 1usize;
    let mut depth = 1usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b'\\' => idx += command_token_len(&rest[idx..]),
            b'%' => idx += skip_comment_len(&rest[idx..]),
            b'\n' => {
                if match_blank_line_at(&rest[idx..]).is_some() {
                    return None;
                }
                idx += 1;
            }
            b'{' => {
                depth += 1;
                idx += 1;
            }
            b'}' => {
                depth -= 1;
                idx += 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {
                if bytes[idx].is_ascii() {
                    idx += 1;
                } else {
                    let ch = rest[idx..].chars().next()?;
                    idx += ch.len_utf8();
                }
            }
        }
    }
    None
}

fn is_verbatim_env(name: &str) -> bool {
    matches!(name, "verbatim" | "lstlisting" | "minted" | "comment")
}

fn is_math_env(name: &str) -> bool {
    matches!(
        name,
        "equation"
            | "equation*"
            | "align"
            | "align*"
            | "gather"
            | "gather*"
            | "multline"
            | "multline*"
            | "flalign"
            | "flalign*"
            | "alignat"
            | "alignat*"
            | "eqnarray"
            | "eqnarray*"
            | "displaymath"
            | "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "cases"
            | "aligned"
            | "gathered"
            | "split"
    )
}

fn is_heading_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "\\part"
            | "\\part*"
            | "\\addpart"
            | "\\addpart*"
            | "\\chapter"
            | "\\chapter*"
            | "\\addchap"
            | "\\addchap*"
            | "\\section"
            | "\\section*"
            | "\\addsec"
            | "\\addsec*"
            | "\\subsection"
            | "\\subsection*"
            | "\\subsubsection"
            | "\\subsubsection*"
    )
}

fn is_preamble_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "\\documentclass"
            | "\\usepackage"
            | "\\RequirePackage"
            | "\\addbibresource"
            | "\\bibliographystyle"
            | "\\title"
            | "\\author"
            | "\\date"
            | "\\geometry"
            | "\\newcommand"
            | "\\newcommand*"
            | "\\renewcommand"
            | "\\renewcommand*"
            | "\\providecommand"
            | "\\providecommand*"
            | "\\newenvironment"
            | "\\newenvironment*"
            | "\\renewenvironment"
            | "\\renewenvironment*"
            | "\\definecolor"
            | "\\def"
            | "\\let"
            | "\\setlength"
    )
}

fn is_standalone_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "\\maketitle"
            | "\\tableofcontents"
            | "\\newpage"
            | "\\clearpage"
            | "\\pagebreak"
            | "\\input"
            | "\\include"
            | "\\bibliography"
            | "\\printbibliography"
            | "\\twocolumn"
            | "\\onecolumn"
            | "\\balance"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use hlx_span::LineIndex;

    fn collect_all_errors(tree: &PureSyntaxTree) -> Vec<(usize, DiagnosticCode)> {
        let mut out: Vec<(usize, DiagnosticCode)> = tree
            .file_errors
            .iter()
            .map(|e| (e.offset, e.code))
            .collect();
        for u in &tree.units {
            for e in u.errors.iter() {
                out.push((u.base_offset + e.offset, e.code));
            }
        }
        out
    }

    #[test]
    fn parses_all_core_latex_constructs_into_cst_nodes() {
        let src = "\
\\documentclass[10pt]{article}
\\usepackage{amsmath}
\\newcommand{\\greet}[1]{Hello #1!}
% Top-level comment
\\begin{document}
\\section{Intro}\\label{sec:intro}
Text with \\textbf{bold}, \\%, \\$, \\{, \\}, $x^2 + y_1 = z$, and \\(a + b\\).
Half-open math interval $[0, 1)$ produces no error.

$$E = mc^2$$

\\[\\int_0^1 x^2 dx\\]

\\begin{tabular}{lr}
A & B \\\\
C & D \\\\
\\end{tabular}

\\begin{verbatim}
unbalanced { and $ and % inside verbatim are ignored
\\end{verbatim}
\\end{document}
";
        let tree = PureSyntaxTree::parse_document(src);
        assert!(tree.has_document_env);
        assert!(
            collect_all_errors(&tree).is_empty(),
            "unexpected errors: {:?}",
            collect_all_errors(&tree)
        );

        let has_kind = |k: CstNodeKind| tree.units.iter().any(|u| u.node.contains_kind(k));
        assert!(has_kind(CstNodeKind::Command));
        assert!(has_kind(CstNodeKind::CurlyGroup));
        assert!(has_kind(CstNodeKind::BracketGroup));
        assert!(has_kind(CstNodeKind::Environment));
        assert!(has_kind(CstNodeKind::BeginTag));
        assert!(has_kind(CstNodeKind::EndTag));
        assert!(has_kind(CstNodeKind::InlineMath));
        assert!(has_kind(CstNodeKind::DisplayMath));
        assert!(has_kind(CstNodeKind::TableCellSep));
        assert!(has_kind(CstNodeKind::RowSep));
        assert!(has_kind(CstNodeKind::Superscript));
        assert!(has_kind(CstNodeKind::Subscript));
        assert!(has_kind(CstNodeKind::VerbatimBody));
        assert!(has_kind(CstNodeKind::Text));

        // Heading ends right after `{Intro}` so `\label{sec:intro}` is in the following paragraph.
        let heading = tree
            .units
            .iter()
            .find(|u| u.block_kind == RawBlockKind::Heading)
            .expect("heading unit");
        assert_eq!(&src[heading.base_offset..heading.end()], "\\section{Intro}");
    }

    #[test]
    fn error_resilience_reports_exact_offsets_and_preserves_surrounding_blocks() {
        let src = "\
\\documentclass{article}
\\begin{document}
\\section{One}
Unclosed \\textbf{brace here

Valid paragraph after unclosed brace.

Unclosed inline math $x + y

Second valid paragraph.

Unclosed paren \\(a + b

\\begin{itemize}
\\item Missing end itemize
\\end{enumerate}

\\begin{itemize}
\\item Unclosed before end document
\\end{document}
";
        let tree = PureSyntaxTree::parse_document(src);
        let idx = LineIndex::new(src);
        let errs = collect_all_errors(&tree);

        let brace_off = src.find("\\textbf{").unwrap() + "\\textbf".len();
        let brace_lc = idx.offset_to_line_col(brace_off).unwrap();
        assert!(
            errs.iter().any(|&(off, code)| {
                code == DiagnosticCode::UnclosedGroup
                    && idx.offset_to_line_col(off).unwrap() == brace_lc
            }),
            "expected UnclosedGroup at {brace_lc:?}, got {errs:?}"
        );

        let dollar_off = src.find("$x + y").unwrap();
        assert!(
            errs.iter()
                .any(|&(off, code)| off == dollar_off && code == DiagnosticCode::SyntaxError),
            "expected unclosed `$` diagnostic at {dollar_off}, got {errs:?}"
        );

        let paren_off = src.find("\\(a + b").unwrap();
        assert!(
            errs.iter()
                .any(|&(off, code)| off == paren_off && code == DiagnosticCode::SyntaxError),
            "expected unclosed `\\(` diagnostic at {paren_off}, got {errs:?}"
        );

        let mismatch_off = src.find("\\end{enumerate}").unwrap();
        assert!(
            errs.iter().any(|&(off, code)| {
                off == mismatch_off && code == DiagnosticCode::UnclosedEnvironment
            }),
            "expected mismatched end diagnostic at {mismatch_off}, got {errs:?}"
        );

        // Verify valid paragraphs still extracted as separate clean blocks.
        let blocks = tree.extract_blocks(src);
        assert!(
            blocks
                .iter()
                .any(|b| src[b.range.start..b.range.end].contains("Valid paragraph after unclosed"))
        );
        assert!(
            blocks
                .iter()
                .any(|b| src[b.range.start..b.range.end].contains("Second valid paragraph"))
        );
        // `\end{document}` was NOT consumed by the inner unclosed itemize.
        assert!(tree.doc_end_range.is_some());
    }

    #[test]
    fn nested_unclosed_braces_and_stray_close_never_panic_or_hang() {
        let mut src = String::from("\\begin{document}\n");
        src.push_str(&"{".repeat(200));
        src.push_str("\n\nRecovered.\n");
        src.push_str("} stray\n\\end{document}\n");

        let tree = PureSyntaxTree::parse_document(&src);
        assert!(tree.doc_end_range.is_some());
        assert!(
            tree.extract_blocks(&src)
                .iter()
                .any(|b| src[b.range.start..b.range.end].contains("Recovered"))
        );
        let errs = collect_all_errors(&tree);
        assert!(
            errs.iter()
                .any(|&(_, c)| c == DiagnosticCode::UnclosedGroup)
        );
        assert!(errs.iter().any(|&(_, c)| c == DiagnosticCode::SyntaxError));
    }

    #[test]
    fn incremental_update_matches_full_parse_across_edits() {
        let base = "\
\\documentclass{article}
\\begin{document}
\\section{Alpha}
First paragraph stays untouched.

Second paragraph will be edited here.

Third paragraph stays untouched.
\\end{document}
";
        let mut tree = PureSyntaxTree::parse_document(base);
        let mut current = base.to_owned();

        let edits: Vec<(&str, &str)> = vec![
            // In-place edit
            ("will be edited", "WAS EDITED"),
            // Paragraph split
            ("EDITED here.", "EDITED.\n\nSplit new paragraph here."),
            // Paragraph merge
            ("EDITED.\n\nSplit", "EDITED merged Split"),
            // Section insertion
            (
                "Third paragraph",
                "\\section{Beta}\nInserted.\n\nThird paragraph",
            ),
            // Introducing an unclosed brace (falls back cleanly)
            ("Inserted.", "Broken \\textbf{oops"),
            // Fixing the unclosed brace
            ("Broken \\textbf{oops", "Fixed \\textbf{ok}"),
        ];

        for (needle, repl) in edits {
            let start = current.find(needle).expect("needle present");
            let end = start + needle.len();
            let old_text = current.clone();
            current.replace_range(start..end, repl);
            let delta = (current.len() as isize) - (old_text.len() as isize);

            tree = tree.update_incremental(&old_text, &current, &(start..end), delta, repl);
            let fresh = PureSyntaxTree::parse_document(&current);

            let inc_blocks: Vec<_> = tree
                .extract_blocks(&current)
                .into_iter()
                .map(|b| (b.kind, b.in_document_body, b.range, b.content_hash))
                .collect();
            let fresh_blocks: Vec<_> = fresh
                .extract_blocks(&current)
                .into_iter()
                .map(|b| (b.kind, b.in_document_body, b.range, b.content_hash))
                .collect();
            assert_eq!(
                inc_blocks, fresh_blocks,
                "blocks diverged after edit `{needle}` -> `{repl}`"
            );
            assert_eq!(
                collect_all_errors(&tree),
                collect_all_errors(&fresh),
                "errors diverged after edit `{needle}` -> `{repl}`"
            );
        }
    }

    #[test]
    fn incremental_edit_reuses_unchanged_unit_arcs() {
        let base = "\
\\documentclass{article}
\\begin{document}
\\section{Alpha}
Paragraph one unchanged.

Paragraph two unchanged.

Paragraph three changes here.

Paragraph four unchanged.

Paragraph five unchanged.
\\end{document}
";
        let tree = PureSyntaxTree::parse_document(base);
        // units: [0]=documentclass, [1]=section, [2]=p1, [3]=p2, [4]=p3, [5]=p4, [6]=p5
        let p1_node_ptr = Arc::as_ptr(&tree.units[2].node);
        let p5_node_ptr = Arc::as_ptr(&tree.units[6].node);

        let needle = "Paragraph three changes here.";
        let repl = "Paragraph three UPDATED cleanly here.";
        let start = base.find(needle).unwrap();
        let end = start + needle.len();
        let mut next = base.to_owned();
        next.replace_range(start..end, repl);
        let delta = (next.len() as isize) - (base.len() as isize);

        let updated = tree.update_incremental(base, &next, &(start..end), delta, repl);
        assert_eq!(Arc::as_ptr(&updated.units[2].node), p1_node_ptr);
        assert_eq!(Arc::as_ptr(&updated.units[6].node), p5_node_ptr);
        assert_eq!(
            updated.units[6].base_offset,
            next.find("Paragraph five").unwrap()
        );
    }

    #[test]
    fn comment_lines_do_not_split_paragraphs_and_unclosed_display_math_recovers() {
        let src = "\
\\begin{document}
Line one
% a comment line
line two

$$a + b

After broken display math.

\\[c + d

After broken bracket math.
\\end{document}
";
        let tree = PureSyntaxTree::parse_document(src);
        let blocks = tree.extract_blocks(src);
        assert!(
            blocks.iter().any(|b| {
                let s = &src[b.range.start..b.range.end];
                s.contains("Line one") && s.contains("line two")
            }),
            "comment line should not split paragraph: {:?}",
            blocks
                .iter()
                .map(|b| &src[b.range.start..b.range.end])
                .collect::<Vec<_>>()
        );
        assert!(
            blocks
                .iter()
                .any(|b| src[b.range.start..b.range.end].contains("After broken display math"))
        );
        assert!(
            blocks
                .iter()
                .any(|b| src[b.range.start..b.range.end].contains("After broken bracket math"))
        );
        let errs = collect_all_errors(&tree);
        assert!(
            errs.iter()
                .filter(|&&(_, c)| c == DiagnosticCode::SyntaxError)
                .count()
                >= 2,
            "expected errors for unclosed $$ and \\[, got {errs:?}"
        );
    }
}
