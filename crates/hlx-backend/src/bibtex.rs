use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use comemo::Tracked;
use hlx_span::{LineIndex, SourceLocation, SpanId};
use hlx_vfs::FileId;

use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity};
use crate::eval::{InlineAtom, TextStyle};
use crate::world::{EvalWorld, record_memo_miss};

/// Maximum `@string` macro expansion depth to guard against circular references.
const MAX_STRING_EXPANSION_DEPTH: usize = 32;
/// Maximum byte length of one resolved field value; longer expansions are truncated.
const MAX_STRING_VALUE_LEN: usize = 64 * 1024;
/// Maximum number of `@string` macro expansions while resolving one field value.
const MAX_STRING_EXPANSIONS: usize = 10_000;

/// Built-in bibliography formatting and sorting style selected by `\bibliographystyle{...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum BibStyle {
    /// Sorted alphabetically by author/year/title; numeric labels `[1]`, `[2]`.
    #[default]
    Plain,
    /// Ordered by first citation appearance in the document; numeric labels `[1]`, `[2]`.
    Unsrt,
    /// Like `Plain` with abbreviated author first names (`D. E. Knuth`); numeric labels.
    Abbrv,
    /// Sorted alphabetically; author-year labels (`[Knu84]`, `[Lam94]`) with disambiguation (`a`, `b`).
    Alpha,
}

impl BibStyle {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "plain" | "ieeetr" | "acm" | "siam" => Some(Self::Plain),
            "unsrt" => Some(Self::Unsrt),
            "abbrv" => Some(Self::Abbrv),
            "alpha" => Some(Self::Alpha),
            _ => None,
        }
    }
}

/// Standard BibTeX entry categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BibEntryType {
    Article,
    InProceedings,
    Conference,
    Book,
    InCollection,
    PhdThesis,
    MastersThesis,
    TechReport,
    Misc,
    Unpublished,
    Other,
}

impl BibEntryType {
    fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "article" => Self::Article,
            "inproceedings" => Self::InProceedings,
            "conference" => Self::Conference,
            "book" => Self::Book,
            "incollection" => Self::InCollection,
            "phdthesis" => Self::PhdThesis,
            "mastersthesis" => Self::MastersThesis,
            "techreport" => Self::TechReport,
            "misc" => Self::Misc,
            "unpublished" => Self::Unpublished,
            _ => Self::Other,
        }
    }
}

/// Parsed author or editor name in BibTeX (`Last, First` or `First Last` or `others`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BibName {
    pub(crate) first: String,
    pub(crate) last: String,
    pub(crate) jr: String,
    pub(crate) is_others: bool,
}

/// Single parsed `@entry{key, ...}` from a `.bib` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BibEntry {
    /// Original citation key preserving case.
    pub(crate) key: String,
    /// Lowercased lookup key for case-insensitive matching.
    pub(crate) key_lower: String,
    pub(crate) entry_type: BibEntryType,
    pub(crate) file_id: FileId,
    pub(crate) location: Option<SourceLocation>,
    /// Normalized lowercase field names -> unescaped/resolved raw field values.
    pub(crate) fields: BTreeMap<String, String>,
}

impl BibEntry {
    fn field(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StringAtom {
    Literal(String),
    MacroRef { name: String, offset: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StringDef {
    file_id: FileId,
    def_offset: usize,
    parts: Vec<StringAtom>,
}

/// Parsed representation of a single `.bib` file produced by [`parse_bib_source`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedBibFile {
    pub(crate) file_id: FileId,
    pub(crate) entries: Vec<BibEntry>,
    strings: BTreeMap<String, StringDef>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

/// Memoized `.bib` parser tracked via `comemo` against `world.file_content(file_id)`.
#[comemo::memoize]
pub(crate) fn parse_bib_file_memo(
    file_id: FileId,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<ParsedBibFile> {
    record_memo_miss();
    let Some(hashed) = world.file_content(file_id) else {
        return Arc::new(ParsedBibFile {
            file_id,
            entries: Vec::new(),
            strings: BTreeMap::new(),
            diagnostics: Vec::new(),
        });
    };
    match std::str::from_utf8(hashed.bytes.as_ref()) {
        Ok(src) => Arc::new(parse_bib_source(file_id, src)),
        Err(_) => Arc::new(ParsedBibFile {
            file_id,
            entries: Vec::new(),
            strings: BTreeMap::new(),
            diagnostics: vec![Diagnostic::new(
                Severity::Error,
                DiagnosticCode::InvalidUtf8,
                SpanId::DETACHED,
                None,
                format!("BibTeX file {file_id} contains invalid UTF-8"),
                None,
            )],
        }),
    }
}

/// Parses raw `.bib` source text into entries, `@string` macros, and exact-location diagnostics.
pub(crate) fn parse_bib_source(file_id: FileId, source: &str) -> ParsedBibFile {
    let line_index = LineIndex::new(source);
    let mut parser = BibParser {
        file_id,
        src: source,
        pos: 0,
        line_index: &line_index,
        strings: default_month_strings(file_id),
        user_string_keys: BTreeSet::new(),
        entries: Vec::new(),
        diagnostics: Vec::new(),
    };

    if source.trim().is_empty() {
        let loc = line_index.source_location(file_id, 0).ok();
        parser.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagnosticCode::SyntaxError,
            SpanId::DETACHED,
            loc,
            "bibliography file is empty".to_owned(),
            None,
        ));
    } else {
        parser.parse_all();
    }

    ParsedBibFile {
        file_id,
        entries: parser.entries,
        strings: parser.strings,
        diagnostics: parser.diagnostics,
    }
}

fn default_month_strings(file_id: FileId) -> BTreeMap<String, StringDef> {
    let months = [
        ("jan", "January"),
        ("feb", "February"),
        ("mar", "March"),
        ("apr", "April"),
        ("may", "May"),
        ("jun", "June"),
        ("jul", "July"),
        ("aug", "August"),
        ("sep", "September"),
        ("oct", "October"),
        ("nov", "November"),
        ("dec", "December"),
    ];
    let mut map = BTreeMap::new();
    for (k, v) in months {
        map.insert(
            k.to_owned(),
            StringDef {
                file_id,
                def_offset: 0,
                parts: vec![StringAtom::Literal(v.to_owned())],
            },
        );
    }
    map
}

struct BibParser<'a> {
    file_id: FileId,
    src: &'a str,
    pos: usize,
    line_index: &'a LineIndex,
    strings: BTreeMap<String, StringDef>,
    user_string_keys: BTreeSet<String>,
    entries: Vec<BibEntry>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> BibParser<'a> {
    fn loc_at(&self, offset: usize) -> Option<SourceLocation> {
        let clamped = offset.min(self.src.len());
        self.line_index.source_location(self.file_id, clamped).ok()
    }

    fn emit_error(&mut self, offset: usize, code: DiagnosticCode, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Error,
            code,
            SpanId::DETACHED,
            self.loc_at(offset),
            message.into(),
            None,
        ));
    }

    fn emit_warning(&mut self, offset: usize, code: DiagnosticCode, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Warning,
            code,
            SpanId::DETACHED,
            self.loc_at(offset),
            message.into(),
            None,
        ));
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'%' {
                while let Some(cb) = self.peek_byte() {
                    self.pos += 1;
                    if cb == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn parse_all(&mut self) {
        let mut seen_keys = BTreeSet::new();
        while self.pos < self.src.len() {
            // Skip non-@ comment prose between entries.
            if let Some(rel) = self.rest().find('@') {
                self.pos += rel;
            } else {
                break;
            }

            let at_offset = self.pos;
            self.pos += 1; // consume '@'

            let type_start = self.pos;
            while let Some(b) = self.peek_byte() {
                if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let entry_type_raw = &self.src[type_start..self.pos];
            if entry_type_raw.is_empty() {
                self.emit_error(
                    at_offset,
                    DiagnosticCode::SyntaxError,
                    "expected BibTeX entry type after `@`",
                );
                continue;
            }
            let entry_type_lower = entry_type_raw.to_ascii_lowercase();

            self.skip_ws_and_comments();
            let close_delim = match self.peek_byte() {
                Some(b'{') => {
                    self.pos += 1;
                    b'}'
                }
                Some(b'(') => {
                    self.pos += 1;
                    b')'
                }
                _ => {
                    if entry_type_lower == "comment" {
                        // `@comment` without delimiter skips until end of line.
                        while let Some(b) = self.peek_byte() {
                            self.pos += 1;
                            if b == b'\n' {
                                break;
                            }
                        }
                        continue;
                    }
                    self.emit_error(
                        self.pos,
                        DiagnosticCode::SyntaxError,
                        format!("expected `{{` or `(` after `@{entry_type_raw}`"),
                    );
                    continue;
                }
            };

            match entry_type_lower.as_str() {
                "comment" => {
                    self.skip_balanced_until(close_delim);
                }
                "preamble" => {
                    let _ = self.parse_value_parts(close_delim);
                    self.skip_ws_and_comments();
                    if self.peek_byte() == Some(close_delim) {
                        self.pos += 1;
                    } else {
                        self.emit_error(
                            at_offset,
                            DiagnosticCode::UnclosedGroup,
                            "unclosed `@preamble` block",
                        );
                    }
                }
                "string" => {
                    self.parse_string_directive(at_offset, close_delim);
                }
                _ => {
                    if let Some(entry) = self.parse_entry(at_offset, &entry_type_lower, close_delim)
                    {
                        if !seen_keys.insert(entry.key_lower.clone()) {
                            self.emit_warning(
                                at_offset,
                                DiagnosticCode::SyntaxError,
                                format!("duplicate BibTeX citation key `{}`", entry.key),
                            );
                        } else {
                            self.entries.push(entry);
                        }
                    }
                }
            }
        }
    }

    fn skip_balanced_until(&mut self, close_delim: u8) {
        let mut depth = 1usize;
        let open_delim = if close_delim == b'}' { b'{' } else { b'(' };
        let mut escaped = false;
        while let Some(b) = self.peek_byte() {
            self.pos += 1;
            if escaped {
                escaped = false;
                continue;
            }
            if b == b'\\' {
                escaped = true;
            } else if b == open_delim || b == b'{' {
                depth += 1;
            } else if b == close_delim || b == b'}' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return;
                }
            }
        }
    }

    fn parse_string_directive(&mut self, at_offset: usize, close_delim: u8) {
        self.skip_ws_and_comments();
        let name_start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let macro_name = self.src[name_start..self.pos].to_ascii_lowercase();
        if macro_name.is_empty() {
            self.emit_error(
                self.pos,
                DiagnosticCode::SyntaxError,
                "expected macro name in `@string` directive",
            );
            self.skip_balanced_until(close_delim);
            return;
        }
        self.skip_ws_and_comments();
        if self.peek_byte() != Some(b'=') {
            self.emit_error(
                self.pos,
                DiagnosticCode::SyntaxError,
                format!("expected `=` after `@string` key `{macro_name}`"),
            );
            self.skip_balanced_until(close_delim);
            return;
        }
        self.pos += 1;
        let parts = self.parse_value_parts(close_delim);
        self.skip_ws_and_comments();
        if self.peek_byte() == Some(close_delim) {
            self.pos += 1;
        } else {
            self.emit_error(
                at_offset,
                DiagnosticCode::UnclosedGroup,
                format!("unclosed `@string` directive for `{macro_name}`"),
            );
        }
        if !self.user_string_keys.insert(macro_name.clone()) {
            self.emit_warning(
                name_start,
                DiagnosticCode::SyntaxError,
                format!("redefined `@string` macro `{macro_name}`"),
            );
        }
        self.strings.insert(
            macro_name,
            StringDef {
                file_id: self.file_id,
                def_offset: name_start,
                parts,
            },
        );
    }

    fn parse_entry(
        &mut self,
        at_offset: usize,
        entry_type_lower: &str,
        close_delim: u8,
    ) -> Option<BibEntry> {
        self.skip_ws_and_comments();
        let key_start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b == b',' || b == close_delim || b.is_ascii_whitespace() {
                break;
            }
            self.pos += 1;
        }
        let key = self.src[key_start..self.pos].trim().to_owned();
        if key.is_empty() {
            self.emit_error(
                key_start,
                DiagnosticCode::SyntaxError,
                format!("missing citation key in `@{entry_type_lower}` entry"),
            );
            self.skip_balanced_until(close_delim);
            return None;
        }

        self.skip_ws_and_comments();
        if self.peek_byte() == Some(b',') {
            self.pos += 1;
        } else if self.peek_byte() == Some(close_delim) {
            self.pos += 1;
            return Some(BibEntry {
                key_lower: key.to_ascii_lowercase(),
                key,
                entry_type: BibEntryType::from_str(entry_type_lower),
                file_id: self.file_id,
                location: self.loc_at(at_offset),
                fields: BTreeMap::new(),
            });
        } else {
            self.emit_error(
                self.pos,
                DiagnosticCode::SyntaxError,
                format!("expected `,` after citation key `{key}`"),
            );
            self.skip_to_entry_recovery(close_delim);
        }

        let mut raw_fields: BTreeMap<String, Vec<StringAtom>> = BTreeMap::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek_byte() {
                None => {
                    self.emit_error(
                        at_offset,
                        DiagnosticCode::UnclosedGroup,
                        format!("unclosed BibTeX entry `{key}`"),
                    );
                    break;
                }
                Some(b) if b == close_delim => {
                    self.pos += 1;
                    break;
                }
                Some(b',') => {
                    self.pos += 1;
                    continue;
                }
                Some(b'@') => {
                    // Missing closing delimiter before next entry: recover cleanly!
                    self.emit_error(
                        at_offset,
                        DiagnosticCode::UnclosedGroup,
                        format!("missing closing delimiter for BibTeX entry `{key}`"),
                    );
                    break;
                }
                _ => {}
            }

            let fname_start = self.pos;
            while let Some(b) = self.peek_byte() {
                if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let field_name = self.src[fname_start..self.pos].to_ascii_lowercase();
            if field_name.is_empty() {
                self.emit_error(
                    fname_start,
                    DiagnosticCode::SyntaxError,
                    format!("expected field name in BibTeX entry `{key}`"),
                );
                if !self.skip_to_next_field_or_end(close_delim) {
                    break;
                }
                continue;
            }

            self.skip_ws_and_comments();
            if self.peek_byte() != Some(b'=') {
                self.emit_error(
                    self.pos,
                    DiagnosticCode::SyntaxError,
                    format!("expected `=` after field `{field_name}` in entry `{key}`"),
                );
                if !self.skip_to_next_field_or_end(close_delim) {
                    break;
                }
                continue;
            }
            self.pos += 1;

            let parts = self.parse_value_parts(close_delim);
            if !field_name.is_empty() {
                raw_fields.insert(field_name, parts);
            }

            self.skip_ws_and_comments();
            match self.peek_byte() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b) if b == close_delim => {
                    self.pos += 1;
                    break;
                }
                Some(b'@') => {
                    self.emit_error(
                        at_offset,
                        DiagnosticCode::UnclosedGroup,
                        format!("missing closing delimiter for BibTeX entry `{key}`"),
                    );
                    break;
                }
                None => {
                    self.emit_error(
                        at_offset,
                        DiagnosticCode::UnclosedGroup,
                        format!("unclosed BibTeX entry `{key}`"),
                    );
                    break;
                }
                Some(_) => {
                    self.emit_error(
                        self.pos,
                        DiagnosticCode::SyntaxError,
                        format!("expected `,` or closing delimiter in entry `{key}`"),
                    );
                    if !self.skip_to_next_field_or_end(close_delim) {
                        break;
                    }
                }
            }
        }

        // Resolve `@string` macros inside fields (after reading all strings seen so far).
        let mut fields = BTreeMap::new();
        for (fname, parts) in raw_fields {
            let mut visiting = Vec::new();
            let mut resolved = String::new();
            let mut expansions = 0;
            self.eval_string_parts(&parts, &mut visiting, 0, &mut resolved, &mut expansions);
            if resolved.len() >= MAX_STRING_VALUE_LEN || expansions >= MAX_STRING_EXPANSIONS {
                self.emit_warning(
                    at_offset,
                    DiagnosticCode::MacroRecursionLimit,
                    format!("`@string` expansion limit reached in entry `{key}`; value truncated"),
                );
            }
            let normalized = normalize_ws(&resolved);
            fields.insert(fname, normalized);
        }

        Some(BibEntry {
            key_lower: key.to_ascii_lowercase(),
            key,
            entry_type: BibEntryType::from_str(entry_type_lower),
            file_id: self.file_id,
            location: self.loc_at(at_offset),
            fields,
        })
    }

    fn skip_to_entry_recovery(&mut self, close_delim: u8) {
        while let Some(b) = self.peek_byte() {
            if b == b',' || b == close_delim || b == b'@' {
                if b == b',' {
                    self.pos += 1;
                }
                return;
            }
            self.pos += 1;
        }
    }

    /// Returns `true` if a comma was found (more fields follow), `false` if entry ended.
    fn skip_to_next_field_or_end(&mut self, close_delim: u8) -> bool {
        let mut brace_depth = 0usize;
        while let Some(b) = self.peek_byte() {
            if b == b'@' && brace_depth == 0 {
                return false;
            }
            if b == b'{' {
                brace_depth += 1;
                self.pos += 1;
                continue;
            }
            if b == b'}' {
                if brace_depth == 0 && close_delim == b'}' {
                    self.pos += 1;
                    return false;
                }
                brace_depth = brace_depth.saturating_sub(1);
                self.pos += 1;
                continue;
            }
            if b == close_delim && brace_depth == 0 {
                self.pos += 1;
                return false;
            }
            if b == b',' && brace_depth == 0 {
                self.pos += 1;
                return true;
            }
            self.pos += 1;
        }
        false
    }

    fn parse_value_parts(&mut self, close_delim: u8) -> Vec<StringAtom> {
        let mut parts = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let atom = match self.peek_byte() {
                Some(b'{') => self.parse_braced_value(),
                Some(b'"') => self.parse_quoted_value(),
                Some(b) if b.is_ascii_digit() => self.parse_bare_number(),
                Some(b) if b.is_ascii_alphabetic() || b == b'_' => self.parse_macro_ref(),
                _ => {
                    self.emit_error(
                        self.pos,
                        DiagnosticCode::SyntaxError,
                        "expected BibTeX field value (`{...}`, `\"...\"`, number, or `@string` key)",
                    );
                    break;
                }
            };
            parts.push(atom);

            self.skip_ws_and_comments();
            if self.peek_byte() == Some(b'#') {
                self.pos += 1;
                continue;
            }
            if matches!(self.peek_byte(), None | Some(b',') | Some(b'@'))
                || self.peek_byte() == Some(close_delim)
            {
                break;
            }
            break;
        }
        parts
    }

    fn parse_braced_value(&mut self) -> StringAtom {
        let open_pos = self.pos;
        self.pos += 1; // '{'
        let start = self.pos;
        let mut depth = 1usize;
        let mut escaped = false;
        while let Some(b) = self.peek_byte() {
            if escaped {
                escaped = false;
                self.pos += 1;
                continue;
            }
            match b {
                b'\\' => {
                    escaped = true;
                    self.pos += 1;
                }
                b'{' => {
                    depth += 1;
                    self.pos += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        let s = self.src[start..self.pos].to_owned();
                        self.pos += 1;
                        return StringAtom::Literal(s);
                    }
                    self.pos += 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        self.emit_error(
            open_pos,
            DiagnosticCode::UnclosedGroup,
            "unclosed `{...}` BibTeX field value",
        );
        StringAtom::Literal(self.src[start..self.pos].to_owned())
    }

    fn parse_quoted_value(&mut self) -> StringAtom {
        let open_pos = self.pos;
        self.pos += 1; // '"'
        let start = self.pos;
        let mut brace_depth = 0usize;
        let mut escaped = false;
        while let Some(b) = self.peek_byte() {
            if escaped {
                escaped = false;
                self.pos += 1;
                continue;
            }
            match b {
                b'\\' => {
                    escaped = true;
                    self.pos += 1;
                }
                b'{' => {
                    brace_depth += 1;
                    self.pos += 1;
                }
                b'}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    self.pos += 1;
                }
                b'"' if brace_depth == 0 => {
                    let s = self.src[start..self.pos].to_owned();
                    self.pos += 1;
                    return StringAtom::Literal(s);
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        self.emit_error(
            open_pos,
            DiagnosticCode::UnclosedGroup,
            "unclosed `\"...\"` BibTeX field value",
        );
        StringAtom::Literal(self.src[start..self.pos].to_owned())
    }

    fn parse_bare_number(&mut self) -> StringAtom {
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        StringAtom::Literal(self.src[start..self.pos].to_owned())
    }

    fn parse_macro_ref(&mut self) -> StringAtom {
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':' {
                self.pos += 1;
            } else {
                break;
            }
        }
        StringAtom::MacroRef {
            name: self.src[start..self.pos].to_ascii_lowercase(),
            offset: start,
        }
    }

    /// Appends `parts` to `out`, expanding `@string` references. Stops once the value or the
    /// expansion budget is exhausted, so exponential fan-out cannot blow up memory or time.
    fn eval_string_parts(
        &mut self,
        parts: &[StringAtom],
        visiting: &mut Vec<String>,
        depth: usize,
        out: &mut String,
        expansions: &mut usize,
    ) {
        for part in parts {
            if out.len() >= MAX_STRING_VALUE_LEN || *expansions >= MAX_STRING_EXPANSIONS {
                return;
            }
            match part {
                StringAtom::Literal(lit) => push_capped(out, lit),
                StringAtom::MacroRef { name, offset } => {
                    if depth >= MAX_STRING_EXPANSION_DEPTH || visiting.contains(name) {
                        self.emit_warning(
                            *offset,
                            DiagnosticCode::MacroRecursionLimit,
                            format!("circular `@string` reference `{name}`"),
                        );
                        continue;
                    }
                    if let Some(def) = self.strings.get(name).cloned() {
                        *expansions += 1;
                        visiting.push(name.clone());
                        self.eval_string_parts(&def.parts, visiting, depth + 1, out, expansions);
                        visiting.pop();
                    } else {
                        self.emit_warning(
                            *offset,
                            DiagnosticCode::SyntaxError,
                            format!("undefined `@string` macro `{name}`"),
                        );
                    }
                }
            }
        }
    }
}

/// Appends `s` to `out` without exceeding [`MAX_STRING_VALUE_LEN`], cutting at a char boundary.
fn push_capped(out: &mut String, s: &str) {
    let room = MAX_STRING_VALUE_LEN.saturating_sub(out.len());
    if s.len() <= room {
        out.push_str(s);
        return;
    }
    let mut end = room;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&s[..end]);
}

/// Merged bibliography database across one or more `.bib` files.
#[derive(Debug, Clone, Default)]
pub(crate) struct BibDatabase {
    /// Ordered entries (preserving first-file / declaration order).
    pub(crate) entries: Vec<BibEntry>,
    /// Map from lowercased citation key to index in `entries`.
    pub(crate) by_key: BTreeMap<String, usize>,
    /// Combined parse & duplicate-key diagnostics.
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl BibDatabase {
    /// Merges multiple [`ParsedBibFile`]s and emits duplicate-key diagnostics when keys collide
    /// across files.
    pub(crate) fn from_parsed_files(files: &[Arc<ParsedBibFile>]) -> Self {
        let mut db = Self::default();
        for f in files {
            db.diagnostics.extend(f.diagnostics.iter().cloned());
            for entry in &f.entries {
                if db.by_key.contains_key(&entry.key_lower) {
                    db.diagnostics.push(Diagnostic::new(
                        Severity::Warning,
                        DiagnosticCode::SyntaxError,
                        SpanId::DETACHED,
                        entry.location,
                        format!("duplicate BibTeX citation key `{}`", entry.key),
                        None,
                    ));
                    continue;
                }
                let idx = db.entries.len();
                db.by_key.insert(entry.key_lower.clone(), idx);
                db.entries.push(entry.clone());
            }
        }
        db
    }
}

/// Returns a fuzzy suggestion (e.g. `Some("did you mean 'knuth1984'?")`) for an undefined citation key.
pub(crate) fn suggest_bib_key(missing: &str, db: &BibDatabase) -> Option<String> {
    let target = missing.trim();
    if target.is_empty() || target.len() > 64 || db.entries.is_empty() {
        return None;
    }
    let target_lower = target.to_ascii_lowercase();
    let max_dist = (target_lower.len() / 3).clamp(2, 4);
    let mut best: Option<(&str, usize)> = None;

    for entry in &db.entries {
        let cand_lower = &entry.key_lower;
        if cand_lower.abs_diff_len(&target_lower) > max_dist {
            continue;
        }
        let dist = levenshtein(&target_lower, cand_lower);
        if dist > 0 && dist <= max_dist {
            let replace = match best {
                None => true,
                Some((best_key, best_dist)) => {
                    dist < best_dist || (dist == best_dist && entry.key.as_str() < best_key)
                }
            };
            if replace {
                best = Some((entry.key.as_str(), dist));
            }
        }
    }

    best.map(|(k, _)| format!("did you mean '{k}'?"))
}

trait StrLenDiff {
    fn abs_diff_len(&self, other: &str) -> usize;
}
impl StrLenDiff for str {
    fn abs_diff_len(&self, other: &str) -> usize {
        self.chars().count().abs_diff(other.chars().count())
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let m = b_chars.len();
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr: Vec<usize> = vec![0; m + 1];

    for (i, ca) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let delete = prev[j + 1] + 1;
            let insert = curr[j] + 1;
            let sub = prev[j] + cost;
            curr[j + 1] = delete.min(insert).min(sub);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[m]
}

// ---------------------------------------------------------------------------
// LaTeX accent & escape decoding + name parsing
// ---------------------------------------------------------------------------

/// Decodes LaTeX accent escapes (`\"o`, `\'e`, `\~n`, `\c{c}`), dashes (`--`, `---`),
/// non-breaking spaces (`~`), and strips protective `{...}` braces.
pub(crate) fn decode_latex_accents(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while pos < input.len() {
        let Some(rest) = input.get(pos..) else {
            break;
        };
        if rest.starts_with("---") {
            out.push('\u{2014}');
            pos += 3;
            continue;
        }
        if rest.starts_with("--") {
            out.push('\u{2013}');
            pos += 2;
            continue;
        }
        if rest.starts_with("``") {
            out.push('\u{201C}');
            pos += 2;
            continue;
        }
        if rest.starts_with("''") {
            out.push('\u{201D}');
            pos += 2;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        match ch {
            '~' => {
                out.push('\u{00A0}');
                pos += 1;
            }
            '{' | '}' => {
                // Protective braces stripped after accent resolution.
                pos += 1;
            }
            '\\' => {
                if let Some((decoded, consumed)) = decode_latex_escape(&rest[1..]) {
                    out.push_str(&decoded);
                    pos += 1 + consumed;
                } else {
                    pos += 1;
                }
            }
            _ => {
                out.push(ch);
                pos += ch.len_utf8();
            }
        }
    }

    out
}

pub(crate) fn decode_latex_escape(after_bs: &str) -> Option<(String, usize)> {
    let first = after_bs.chars().next()?;
    match first {
        '{' | '}' | '$' | '%' | '&' | '#' | '_' => {
            return Some((first.to_string(), first.len_utf8()));
        }
        ' ' | ',' | ';' | ':' => return Some((" ".to_owned(), first.len_utf8())),
        '~' | '^' | '"' | '\'' | '`' | '=' | '.' => {
            let mut rem = &after_bs[first.len_utf8()..];
            let mut consumed = first.len_utf8();
            // Skip spaces before argument unless braced.
            let ws_len = rem.len() - rem.trim_start().len();
            if rem[ws_len..].starts_with('{') {
                rem = &rem[ws_len..];
                consumed += ws_len;
            }
            if let Some(inner) = rem.strip_prefix('{') {
                if let Some(end) = inner.find('}') {
                    let arg = inner[..end].trim();
                    let ch = apply_diacritic(first, arg);
                    return Some((ch, consumed + 1 + end + 1));
                }
            } else if let Some(base) = rem.chars().next() {
                if base == '\\' {
                    if rem.starts_with("\\i") {
                        return Some((apply_diacritic(first, "i"), consumed + 2));
                    }
                    if rem.starts_with("\\j") {
                        return Some((apply_diacritic(first, "j"), consumed + 2));
                    }
                } else {
                    let mut buf = [0u8; 4];
                    let s = base.encode_utf8(&mut buf);
                    return Some((apply_diacritic(first, s), consumed + base.len_utf8()));
                }
            }
            return Some((String::new(), consumed));
        }
        _ => {}
    }

    if first.is_ascii_alphabetic() {
        let cmd_len = after_bs
            .char_indices()
            .take_while(|&(_, c)| c.is_ascii_alphabetic())
            .last()
            .map_or(0, |(i, c)| i + c.len_utf8());
        let cmd = &after_bs[..cmd_len];
        let rem = &after_bs[cmd_len..];

        match cmd {
            "c" | "u" | "v" | "H" | "k" | "r" | "d" | "b" | "t" => {
                let ws_len = rem.len() - rem.trim_start().len();
                let trimmed = &rem[ws_len..];
                if let Some(inner) = trimmed.strip_prefix('{')
                    && let Some(end) = inner.find('}')
                {
                    let arg = inner[..end].trim();
                    let accent = cmd.chars().next().unwrap_or('c');
                    return Some((apply_diacritic(accent, arg), cmd_len + ws_len + 1 + end + 1));
                }
                if let Some(base) = trimmed.chars().next()
                    && base.is_ascii_alphabetic()
                {
                    let mut buf = [0u8; 4];
                    let s = base.encode_utf8(&mut buf);
                    let accent = cmd.chars().next().unwrap_or('c');
                    return Some((
                        apply_diacritic(accent, s),
                        cmd_len + ws_len + base.len_utf8(),
                    ));
                }
            }
            "aa" => return Some(("å".to_owned(), cmd_len)),
            "AA" => return Some(("Å".to_owned(), cmd_len)),
            "ae" => return Some(("æ".to_owned(), cmd_len)),
            "AE" => return Some(("Æ".to_owned(), cmd_len)),
            "oe" => return Some(("œ".to_owned(), cmd_len)),
            "OE" => return Some(("Œ".to_owned(), cmd_len)),
            "o" => return Some(("ø".to_owned(), cmd_len)),
            "O" => return Some(("Ø".to_owned(), cmd_len)),
            "l" => return Some(("ł".to_owned(), cmd_len)),
            "L" => return Some(("Ł".to_owned(), cmd_len)),
            "ss" => return Some(("ß".to_owned(), cmd_len)),
            "i" => return Some(("ı".to_owned(), cmd_len)),
            "j" => return Some(("ȷ".to_owned(), cmd_len)),
            "LaTeX" => return Some(("LaTeX".to_owned(), cmd_len)),
            "TeX" => return Some(("TeX".to_owned(), cmd_len)),
            "emph" | "textit" | "textbf" | "textrm" | "texttt" | "textsf" | "textsc" | "url" => {
                let ws_len = rem.len() - rem.trim_start().len();
                let trimmed = &rem[ws_len..];
                if trimmed.starts_with('{')
                    && let Some((inner, consumed_group)) = take_balanced_braces(trimmed)
                {
                    return Some((
                        decode_latex_accents(&inner),
                        cmd_len + ws_len + consumed_group,
                    ));
                }
            }
            _ => {}
        }
        // Skip trailing whitespace after zero-arg commands.
        let ws = rem.len() - rem.trim_start_matches(' ').len();
        return Some((String::new(), cmd_len + ws));
    }

    Some((first.to_string(), first.len_utf8()))
}

fn take_balanced_braces(s: &str) -> Option<(String, usize)> {
    if !s.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((s[1..i].to_owned(), i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

fn apply_diacritic(kind: char, base_raw: &str) -> String {
    let base = match base_raw {
        "\\i" => "i",
        "\\j" => "j",
        other => other,
    };
    let mapped = match (kind, base) {
        ('"', "a") => Some('ä'),
        ('"', "e") => Some('ë'),
        ('"', "i") => Some('ï'),
        ('"', "o") => Some('ö'),
        ('"', "u") => Some('ü'),
        ('"', "y") => Some('ÿ'),
        ('"', "A") => Some('Ä'),
        ('"', "E") => Some('Ë'),
        ('"', "I") => Some('Ï'),
        ('"', "O") => Some('Ö'),
        ('"', "U") => Some('Ü'),
        ('"', "Y") => Some('Ÿ'),

        ('\'', "a") => Some('á'),
        ('\'', "e") => Some('é'),
        ('\'', "i") => Some('í'),
        ('\'', "o") => Some('ó'),
        ('\'', "u") => Some('ú'),
        ('\'', "y") => Some('ý'),
        ('\'', "c") => Some('ć'),
        ('\'', "n") => Some('ń'),
        ('\'', "s") => Some('ś'),
        ('\'', "z") => Some('ź'),
        ('\'', "A") => Some('Á'),
        ('\'', "E") => Some('É'),
        ('\'', "I") => Some('Í'),
        ('\'', "O") => Some('Ó'),
        ('\'', "U") => Some('Ú'),
        ('\'', "Y") => Some('Ý'),
        ('\'', "C") => Some('Ć'),
        ('\'', "N") => Some('Ń'),
        ('\'', "S") => Some('Ś'),
        ('\'', "Z") => Some('Ź'),

        ('`', "a") => Some('à'),
        ('`', "e") => Some('è'),
        ('`', "i") => Some('ì'),
        ('`', "o") => Some('ò'),
        ('`', "u") => Some('ù'),
        ('`', "A") => Some('À'),
        ('`', "E") => Some('È'),
        ('`', "I") => Some('Ì'),
        ('`', "O") => Some('Ò'),
        ('`', "U") => Some('Ù'),

        ('^', "a") => Some('â'),
        ('^', "e") => Some('ê'),
        ('^', "i") => Some('î'),
        ('^', "o") => Some('ô'),
        ('^', "u") => Some('û'),
        ('^', "A") => Some('Â'),
        ('^', "E") => Some('Ê'),
        ('^', "I") => Some('Î'),
        ('^', "O") => Some('Ô'),
        ('^', "U") => Some('Û'),

        ('~', "a") => Some('ã'),
        ('~', "n") => Some('ñ'),
        ('~', "o") => Some('õ'),
        ('~', "A") => Some('Ã'),
        ('~', "N") => Some('Ñ'),
        ('~', "O") => Some('Õ'),

        ('=', "a") => Some('ā'),
        ('=', "e") => Some('ē'),
        ('=', "i") => Some('ī'),
        ('=', "o") => Some('ō'),
        ('=', "u") => Some('ū'),
        ('=', "A") => Some('Ā'),
        ('=', "E") => Some('Ē'),
        ('=', "I") => Some('Ī'),
        ('=', "O") => Some('Ō'),
        ('=', "U") => Some('Ū'),

        ('.', "c") => Some('ċ'),
        ('.', "e") => Some('ė'),
        ('.', "g") => Some('ġ'),
        ('.', "z") => Some('ż'),
        ('.', "C") => Some('Ċ'),
        ('.', "E") => Some('Ė'),
        ('.', "G") => Some('Ġ'),
        ('.', "I") => Some('İ'),
        ('.', "Z") => Some('Ż'),

        ('c', "c") => Some('ç'),
        ('c', "C") => Some('Ç'),
        ('c', "s") => Some('ş'),
        ('c', "S") => Some('Ş'),
        ('c', "t") => Some('ţ'),
        ('c', "T") => Some('Ţ'),

        ('u', "a") => Some('ă'),
        ('u', "e") => Some('ĕ'),
        ('u', "g") => Some('ğ'),
        ('u', "i") => Some('ĭ'),
        ('u', "o") => Some('ŏ'),
        ('u', "u") => Some('ŭ'),
        ('u', "A") => Some('Ă'),
        ('u', "E") => Some('Ĕ'),
        ('u', "G") => Some('Ğ'),

        ('v', "c") => Some('č'),
        ('v', "d") => Some('ď'),
        ('v', "e") => Some('ě'),
        ('v', "n") => Some('ň'),
        ('v', "r") => Some('ř'),
        ('v', "s") => Some('š'),
        ('v', "t") => Some('ť'),
        ('v', "z") => Some('ž'),
        ('v', "C") => Some('Č'),
        ('v', "D") => Some('Ď'),
        ('v', "E") => Some('Ě'),
        ('v', "N") => Some('Ň'),
        ('v', "R") => Some('Ř'),
        ('v', "S") => Some('Š'),
        ('v', "T") => Some('Ť'),
        ('v', "Z") => Some('Ž'),

        ('H', "o") => Some('ő'),
        ('H', "u") => Some('ű'),
        ('H', "O") => Some('Ő'),
        ('H', "U") => Some('Ű'),

        ('k', "a") => Some('ą'),
        ('k', "e") => Some('ę'),
        ('k', "A") => Some('Ą'),
        ('k', "E") => Some('Ę'),

        ('r', "a") => Some('å'),
        ('r', "u") => Some('ů'),
        ('r', "A") => Some('Å'),
        ('r', "U") => Some('Ů'),

        _ => None,
    };

    if let Some(ch) = mapped {
        return ch.to_string();
    }
    // Font shaping composes a base letter and a combining mark into the accented glyph.
    let mut out = decode_latex_accents(base);
    let mark = match kind {
        '"' => '\u{0308}',
        '\'' => '\u{0301}',
        '`' => '\u{0300}',
        '^' => '\u{0302}',
        '~' => '\u{0303}',
        '=' => '\u{0304}',
        '.' => '\u{0307}',
        'c' => '\u{0327}',
        'u' => '\u{0306}',
        'v' => '\u{030C}',
        'H' => '\u{030B}',
        'k' => '\u{0328}',
        'r' => '\u{030A}',
        'd' => '\u{0323}',
        'b' => '\u{0331}',
        _ => return out,
    };
    if let Some(first) = out.chars().next() {
        out.insert(first.len_utf8(), mark);
    }
    out
}

/// Parses a BibTeX `author` or `editor` string (`Last, First` & `First Last`, `and`, `others`).
pub(crate) fn parse_name_list(raw: &str) -> Vec<BibName> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    split_top_level_and(raw)
        .into_iter()
        .filter_map(|part| parse_single_name(&part))
        .collect()
}

fn split_top_level_and(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b if depth == 0 && b.is_ascii_whitespace() => {
                // Check for `<ws>and<ws>` case-insensitively.
                let mut ws_end = i;
                while ws_end < bytes.len() && bytes[ws_end].is_ascii_whitespace() {
                    ws_end += 1;
                }
                if let Some(after_ws) = raw.get(ws_end..)
                    && after_ws.len() >= 4
                    && after_ws[..3].eq_ignore_ascii_case("and")
                    && after_ws.as_bytes()[3].is_ascii_whitespace()
                {
                    let seg = raw[start..i].trim();
                    if !seg.is_empty() {
                        parts.push(seg.to_owned());
                    }
                    let mut next_start = ws_end + 3;
                    while next_start < bytes.len() && bytes[next_start].is_ascii_whitespace() {
                        next_start += 1;
                    }
                    start = next_start;
                    i = next_start;
                    continue;
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let tail = raw[start..].trim();
    if !tail.is_empty() {
        parts.push(tail.to_owned());
    }
    parts
}

fn parse_single_name(raw: &str) -> Option<BibName> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("others") {
        return Some(BibName {
            first: String::new(),
            last: "et al.".to_owned(),
            jr: String::new(),
            is_others: true,
        });
    }

    let comma_parts = split_top_level_commas(trimmed);
    if comma_parts.len() >= 2 {
        let last = decode_latex_accents(&comma_parts[0]).trim().to_owned();
        if comma_parts.len() == 2 {
            let first = decode_latex_accents(&comma_parts[1]).trim().to_owned();
            return Some(BibName {
                first,
                last,
                jr: String::new(),
                is_others: false,
            });
        }
        let jr = decode_latex_accents(&comma_parts[1]).trim().to_owned();
        let first = decode_latex_accents(&comma_parts[2..].join(", "))
            .trim()
            .to_owned();
        return Some(BibName {
            first,
            last,
            jr,
            is_others: false,
        });
    }

    // `First Middle Last` form (respecting braced multi-word tokens like `{van der Waals}`).
    let tokens = split_top_level_words(trimmed);
    if tokens.is_empty() {
        return None;
    }
    if tokens.len() == 1 {
        return Some(BibName {
            first: String::new(),
            last: decode_latex_accents(&tokens[0]).trim().to_owned(),
            jr: String::new(),
            is_others: false,
        });
    }

    // Detect lowercase `von` particles (e.g. `Johannes van der Waals`).
    let mut von_idx = tokens.len() - 1;
    for (idx, tok) in tokens[..tokens.len() - 1].iter().enumerate() {
        if idx > 0 && tok.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            von_idx = idx;
            break;
        }
    }
    let first = tokens[..von_idx]
        .iter()
        .map(|t| decode_latex_accents(t))
        .collect::<Vec<_>>()
        .join(" ");
    let last = tokens[von_idx..]
        .iter()
        .map(|t| decode_latex_accents(t))
        .collect::<Vec<_>>()
        .join(" ");

    Some(BibName {
        first: first.trim().to_owned(),
        last: last.trim().to_owned(),
        jr: String::new(),
        is_others: false,
    })
}

fn split_top_level_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(s[start..i].trim().to_owned());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[start..].trim().to_owned());
    out
}

fn split_top_level_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
            }
            c if c.is_whitespace() && depth == 0 => {
                if let Some(st) = start.take() {
                    out.push(s[st..i].to_owned());
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(s[st..].to_owned());
    }
    out
}

fn abbreviate_first_names(first: &str) -> String {
    let mut parts = Vec::new();
    for word in first.split_whitespace() {
        if word.contains('-') {
            let hyph: Vec<String> = word
                .split('-')
                .filter_map(|seg| seg.chars().next().map(|c| format!("{c}.")))
                .collect();
            if !hyph.is_empty() {
                parts.push(hyph.join("-"));
            }
        } else if let Some(c) = word.chars().next() {
            parts.push(format!("{c}."));
        }
    }
    parts.join(" ")
}

fn format_single_name(name: &BibName, abbreviate: bool) -> String {
    if name.is_others {
        return "et al.".to_owned();
    }
    let first = if abbreviate && !name.first.is_empty() {
        abbreviate_first_names(&name.first)
    } else {
        name.first.clone()
    };
    let mut out = String::new();
    if !first.is_empty() {
        out.push_str(&first);
        out.push(' ');
    }
    out.push_str(&name.last);
    if !name.jr.is_empty() {
        out.push_str(", ");
        out.push_str(&name.jr);
    }
    out
}

pub(crate) fn format_name_list(names: &[BibName], abbreviate: bool) -> String {
    if names.is_empty() {
        return String::new();
    }
    let has_others = names.last().is_some_and(|n| n.is_others);
    let named: Vec<String> = names
        .iter()
        .filter(|n| !n.is_others)
        .map(|n| format_single_name(n, abbreviate))
        .collect();

    if named.is_empty() {
        return "et al.".to_owned();
    }

    if has_others {
        return format!("{} et al.", named.join(", "));
    }

    match named.len() {
        1 => named[0].clone(),
        2 => format!("{} and {}", named[0], named[1]),
        _ => {
            let head = named[..named.len() - 1].join(", ");
            format!("{head}, and {}", named[named.len() - 1])
        }
    }
}

/// Short author label used by `\citet{key}` (e.g. `"Knuth"`, `"Knuth and Lamport"`, `"Knuth et al."`).
pub(crate) fn format_short_author(entry: &BibEntry) -> String {
    let mut names = parse_name_list(entry.field("author"));
    if names.is_empty() {
        names = parse_name_list(entry.field("editor"));
    }
    if names.is_empty() {
        return entry.key.clone();
    }
    let has_others = names.last().is_some_and(|n| n.is_others);
    let lasts: Vec<&str> = names
        .iter()
        .filter(|n| !n.is_others)
        .map(|n| n.last.as_str())
        .collect();
    if lasts.is_empty() {
        return entry.key.clone();
    }
    if has_others || lasts.len() >= 3 {
        format!("{} et al.", lasts[0])
    } else if lasts.len() == 2 {
        format!("{} and {}", lasts[0], lasts[1])
    } else {
        lasts[0].to_owned()
    }
}

fn alpha_ascii_letters(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphabetic())
        .map(|c| match c {
            'ä' | 'á' | 'à' | 'â' | 'ã' | 'å' | 'ă' | 'ą' | 'ā' => 'a',
            'Ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Å' | 'Ă' | 'Ą' | 'Ā' => 'A',
            'é' | 'è' | 'ê' | 'ë' | 'ě' | 'ę' | 'ē' | 'ė' => 'e',
            'É' | 'È' | 'Ê' | 'Ë' | 'Ě' | 'Ę' | 'Ē' | 'Ė' => 'E',
            'í' | 'ì' | 'î' | 'ï' | 'ī' | 'ĭ' => 'i',
            'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' | 'İ' => 'I',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ő' | 'ō' | 'ŏ' => 'o',
            'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ő' | 'Ō' => 'O',
            'ú' | 'ù' | 'û' | 'ü' | 'ű' | 'ū' | 'ŭ' | 'ů' => 'u',
            'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ű' | 'Ū' | 'Ů' => 'U',
            'ñ' | 'ń' | 'ň' => 'n',
            'Ñ' | 'Ń' | 'Ň' => 'N',
            'ç' | 'ć' | 'č' | 'ċ' => 'c',
            'Ç' | 'Ć' | 'Č' | 'Ċ' => 'C',
            'ś' | 'š' | 'ş' => 's',
            'Ś' | 'Š' | 'Ş' => 'S',
            'ž' | 'ź' | 'ż' => 'z',
            'Ž' | 'Ź' | 'Ż' => 'Z',
            'ř' => 'r',
            'Ř' => 'R',
            'ł' => 'l',
            'Ł' => 'L',
            'ß' => 's',
            other => other,
        })
        .collect()
}

fn compute_alpha_base_label(entry: &BibEntry) -> String {
    let mut names = parse_name_list(entry.field("author"));
    if names.is_empty() {
        names = parse_name_list(entry.field("editor"));
    }
    let has_others = names.last().is_some_and(|n| n.is_others);
    let lasts: Vec<String> = names
        .iter()
        .filter(|n| !n.is_others)
        .map(|n| alpha_ascii_letters(&n.last))
        .filter(|s| !s.is_empty())
        .collect();

    let author_code = match lasts.len() {
        0 => {
            let fallback = alpha_ascii_letters(&entry.key);
            let chars: String = fallback.chars().take(3).collect();
            capitalize_first(&chars)
        }
        1 => {
            let chars: String = lasts[0].chars().take(3).collect();
            let code = capitalize_first(&chars);
            if has_others { format!("{code}+") } else { code }
        }
        2 | 3 => {
            let mut s: String = lasts
                .iter()
                .filter_map(|l| l.chars().next())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if has_others {
                s.push('+');
            }
            s
        }
        _ => {
            let mut s: String = lasts[..3]
                .iter()
                .filter_map(|l| l.chars().next())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            s.push('+');
            s
        }
    };

    let year_digits: String = entry
        .field("year")
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let yr_short = if year_digits.len() >= 2 {
        &year_digits[year_digits.len() - 2..]
    } else {
        year_digits.as_str()
    };

    if author_code.is_empty() {
        format!("{}{}", entry.key, yr_short)
    } else {
        format!("{author_code}{yr_short}")
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(&chars.as_str().to_lowercase());
            out
        }
    }
}

// ---------------------------------------------------------------------------
// Bibliography sorting, labeling, and rich inline atom formatting
// ---------------------------------------------------------------------------

/// Formatted bibliography entry ready for memoized layout & pagination.
#[derive(Debug, Clone)]
pub(crate) struct FormattedBibEntry {
    pub(crate) key_lower: String,
    pub(crate) label: String,
    pub(crate) atoms: Vec<InlineAtom>,
    pub(crate) content_hash: [u8; 32],
}

/// Complete resolved bibliography state produced from [`BibDatabase`] + cited keys + [`BibStyle`].
#[derive(Debug, Clone, Default)]
pub(crate) struct BuiltBibliography {
    pub(crate) entries: Vec<FormattedBibEntry>,
    /// Map from `key_lower` to `(label, author_short)`.
    pub(crate) citations: BTreeMap<String, (String, String)>,
}

/// Selects, orders, labels, and formats all cited (or `\nocite{*}`) bibliography entries.
pub(crate) fn build_bibliography(
    db: &BibDatabase,
    cited_keys_in_order: &[String],
    cite_all: bool,
    style: BibStyle,
    base_font_size_pt: f32,
    bib_span: SpanId,
) -> BuiltBibliography {
    let mut selected_indices: Vec<usize> = Vec::new();
    let mut seen_indices = BTreeSet::new();

    for k in cited_keys_in_order {
        if let Some(&idx) = db.by_key.get(&k.to_ascii_lowercase())
            && seen_indices.insert(idx)
        {
            selected_indices.push(idx);
        }
    }
    if cite_all {
        for idx in 0..db.entries.len() {
            if seen_indices.insert(idx) {
                selected_indices.push(idx);
            }
        }
    }

    if style != BibStyle::Unsrt {
        selected_indices.sort_by(|&ia, &ib| {
            let a = &db.entries[ia];
            let b = &db.entries[ib];
            sort_key(a)
                .cmp(&sort_key(b))
                .then_with(|| a.key_lower.cmp(&b.key_lower))
        });
    }

    // Assign labels (with `alpha` disambiguation suffixes `a`, `b`, ...).
    let mut raw_labels: Vec<String> = Vec::with_capacity(selected_indices.len());
    if style == BibStyle::Alpha {
        let bases: Vec<String> = selected_indices
            .iter()
            .map(|&idx| compute_alpha_base_label(&db.entries[idx]))
            .collect();
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for b in &bases {
            *counts.entry(b.clone()).or_insert(0) += 1;
        }
        let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
        for b in bases {
            let total = counts.get(&b).copied().unwrap_or(1);
            if total > 1 {
                let occ = seen_counts.entry(b.clone()).or_insert(0);
                let suffix = char::from(b'a' + ((*occ as u8) % 26));
                *occ += 1;
                raw_labels.push(format!("{b}{suffix}"));
            } else {
                raw_labels.push(b);
            }
        }
    } else {
        for i in 0..selected_indices.len() {
            raw_labels.push((i + 1).to_string());
        }
    }

    let abbreviate = style == BibStyle::Abbrv;
    let body_style = TextStyle::body(base_font_size_pt);
    let mut entries = Vec::with_capacity(selected_indices.len());
    let mut citations = BTreeMap::new();

    for (pos, &idx) in selected_indices.iter().enumerate() {
        let entry = &db.entries[idx];
        let label = raw_labels[pos].clone();
        let author_short = format_short_author(entry);
        let atoms = format_entry_atoms(entry, abbreviate, body_style, bib_span);

        let mut h = blake3::Hasher::new();
        h.update(entry.key_lower.as_bytes());
        h.update(&[0]);
        h.update(label.as_bytes());
        h.update(&[0]);
        for a in &atoms {
            if let InlineAtom::Text { text, style, .. } = a {
                h.update(text.as_bytes());
                h.update(&[u8::from(style.italic), u8::from(style.bold)]);
            }
        }
        let content_hash = *h.finalize().as_bytes();

        citations.insert(entry.key_lower.clone(), (label.clone(), author_short));
        entries.push(FormattedBibEntry {
            key_lower: entry.key_lower.clone(),
            label,
            atoms,
            content_hash,
        });
    }

    BuiltBibliography { entries, citations }
}

fn sort_key(entry: &BibEntry) -> (String, String, String) {
    let mut names = parse_name_list(entry.field("author"));
    if names.is_empty() {
        names = parse_name_list(entry.field("editor"));
    }
    let author_key = names
        .iter()
        .filter(|n| !n.is_others)
        .map(|n| {
            format!(
                "{} {}",
                n.last.to_ascii_lowercase(),
                n.first.to_ascii_lowercase()
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let year_key = entry.field("year").trim().to_owned();
    let title_key = decode_latex_accents(entry.field("title"))
        .trim()
        .to_ascii_lowercase();
    let primary = if author_key.is_empty() {
        title_key.clone()
    } else {
        author_key
    };
    (primary, year_key, title_key)
}

fn format_entry_atoms(
    entry: &BibEntry,
    abbreviate: bool,
    regular: TextStyle,
    span: SpanId,
) -> Vec<InlineAtom> {
    let mut italic = regular;
    italic.italic = true;

    let mut atoms: Vec<InlineAtom> = Vec::new();
    let push_txt = |atoms: &mut Vec<InlineAtom>, txt: &str, style: TextStyle| {
        if txt.is_empty() {
            return;
        }
        if let Some(InlineAtom::Text {
            text: prev,
            style: prev_st,
            ..
        }) = atoms.last_mut()
            && *prev_st == style
        {
            prev.push_str(txt);
            return;
        }
        atoms.push(InlineAtom::Text {
            text: txt.to_owned(),
            style,
            span,
        });
    };

    let authors = parse_name_list(entry.field("author"));
    let editors = parse_name_list(entry.field("editor"));
    if !authors.is_empty() {
        let formatted = format_name_list(&authors, abbreviate);
        push_txt(&mut atoms, &formatted, regular);
        if !formatted.ends_with('.') {
            push_txt(&mut atoms, ".", regular);
        }
        push_txt(&mut atoms, " ", regular);
    } else if !editors.is_empty() {
        let formatted = format_name_list(&editors, abbreviate);
        let suffix = if editors.len() > 1 {
            "editors"
        } else {
            "editor"
        };
        push_txt(&mut atoms, &format!("{formatted}, {suffix}. "), regular);
    }

    let title = decode_latex_accents(entry.field("title"));
    let journal = decode_latex_accents(entry.field("journal"));
    let booktitle = decode_latex_accents(entry.field("booktitle"));
    let publisher = decode_latex_accents(entry.field("publisher"));
    let school = decode_latex_accents(entry.field("school"));
    let institution = decode_latex_accents(entry.field("institution"));
    let organization = decode_latex_accents(entry.field("organization"));
    let volume = decode_latex_accents(entry.field("volume"));
    let number = decode_latex_accents(entry.field("number"));
    let pages = decode_latex_accents(entry.field("pages"));
    let year = decode_latex_accents(entry.field("year"));
    let month = decode_latex_accents(entry.field("month"));
    let edition = decode_latex_accents(entry.field("edition"));
    let address = decode_latex_accents(entry.field("address"));
    let howpublished = decode_latex_accents(entry.field("howpublished"));
    let note = decode_latex_accents(entry.field("note"));
    let type_field = decode_latex_accents(entry.field("type"));

    match entry.entry_type {
        BibEntryType::Article => {
            if !title.is_empty() {
                push_txt(&mut atoms, &ensure_sentence_period(&title), regular);
                push_txt(&mut atoms, " ", regular);
            }
            if !journal.is_empty() {
                push_txt(&mut atoms, &journal, italic);
            }
            if !volume.is_empty() {
                push_txt(&mut atoms, &format!(", {volume}"), regular);
                if !number.is_empty() {
                    push_txt(&mut atoms, &format!("({number})"), regular);
                }
            } else if !number.is_empty() {
                push_txt(&mut atoms, &format!(", ({number})"), regular);
            }
            if !pages.is_empty() {
                if !volume.is_empty() || !number.is_empty() {
                    push_txt(&mut atoms, &format!(":{pages}"), regular);
                } else {
                    push_txt(&mut atoms, &format!(", pages {pages}"), regular);
                }
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::InProceedings | BibEntryType::Conference => {
            if !title.is_empty() {
                push_txt(&mut atoms, &ensure_sentence_period(&title), regular);
                push_txt(&mut atoms, " ", regular);
            }
            if !booktitle.is_empty() {
                push_txt(&mut atoms, "In ", regular);
                push_txt(&mut atoms, &booktitle, italic);
            }
            if !volume.is_empty() {
                push_txt(&mut atoms, &format!(", volume {volume}"), regular);
            }
            if !pages.is_empty() {
                push_txt(&mut atoms, &format!(", pages {pages}"), regular);
            }
            if !address.is_empty() {
                push_txt(&mut atoms, &format!(", {address}"), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            if !organization.is_empty() {
                push_txt(&mut atoms, &format!(", {organization}"), regular);
            }
            if !publisher.is_empty() {
                push_txt(&mut atoms, &format!(", {publisher}"), regular);
            }
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::Book => {
            if !title.is_empty() {
                push_txt(&mut atoms, &title, italic);
            }
            if !volume.is_empty() {
                push_txt(&mut atoms, &format!(", volume {volume}"), regular);
            }
            if !edition.is_empty() {
                push_txt(&mut atoms, &format!(", {edition} edition"), regular);
            }
            if !title.is_empty() {
                push_txt(&mut atoms, ".", regular);
            }
            let mut pub_parts = Vec::new();
            if !publisher.is_empty() {
                pub_parts.push(publisher.clone());
            }
            if !address.is_empty() {
                pub_parts.push(address.clone());
            }
            if !pub_parts.is_empty() {
                push_txt(&mut atoms, &format!(" {}", pub_parts.join(", ")), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::InCollection => {
            if !title.is_empty() {
                push_txt(&mut atoms, &ensure_sentence_period(&title), regular);
                push_txt(&mut atoms, " ", regular);
            }
            if !booktitle.is_empty() {
                push_txt(&mut atoms, "In ", regular);
                if !editors.is_empty() && !authors.is_empty() {
                    let ed_str = format_name_list(&editors, abbreviate);
                    let ed_lbl = if editors.len() > 1 {
                        "editors"
                    } else {
                        "editor"
                    };
                    push_txt(&mut atoms, &format!("{ed_str}, {ed_lbl}, "), regular);
                }
                push_txt(&mut atoms, &booktitle, italic);
            }
            if !pages.is_empty() {
                push_txt(&mut atoms, &format!(", pages {pages}"), regular);
            }
            if !publisher.is_empty() {
                push_txt(&mut atoms, &format!(". {publisher}"), regular);
            }
            if !address.is_empty() {
                push_txt(&mut atoms, &format!(", {address}"), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::PhdThesis | BibEntryType::MastersThesis => {
            if !title.is_empty() {
                push_txt(&mut atoms, &title, italic);
                push_txt(&mut atoms, ". ", regular);
            }
            let thesis_kind = if !type_field.is_empty() {
                type_field.as_str()
            } else if entry.entry_type == BibEntryType::PhdThesis {
                "PhD thesis"
            } else {
                "Master's thesis"
            };
            push_txt(&mut atoms, thesis_kind, regular);
            if !school.is_empty() {
                push_txt(&mut atoms, &format!(", {school}"), regular);
            }
            if !address.is_empty() {
                push_txt(&mut atoms, &format!(", {address}"), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::TechReport => {
            if !title.is_empty() {
                push_txt(&mut atoms, &ensure_sentence_period(&title), regular);
                push_txt(&mut atoms, " ", regular);
            }
            let rpt = if type_field.is_empty() {
                "Technical Report"
            } else {
                type_field.as_str()
            };
            push_txt(&mut atoms, rpt, regular);
            if !number.is_empty() {
                push_txt(&mut atoms, &format!(" {number}"), regular);
            }
            if !institution.is_empty() {
                push_txt(&mut atoms, &format!(", {institution}"), regular);
            }
            if !address.is_empty() {
                push_txt(&mut atoms, &format!(", {address}"), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            push_txt(&mut atoms, ".", regular);
        }
        BibEntryType::Unpublished | BibEntryType::Misc | BibEntryType::Other => {
            if !title.is_empty() {
                push_txt(&mut atoms, &ensure_sentence_period(&title), regular);
            }
            if !howpublished.is_empty() {
                push_txt(&mut atoms, &format!(" {howpublished}"), regular);
            }
            append_month_year(&mut atoms, &month, &year, regular, span);
            if !atoms.is_empty() && !ends_with_sentence_punct(&atoms) {
                push_txt(&mut atoms, ".", regular);
            }
        }
    }

    if !note.is_empty() {
        push_txt(
            &mut atoms,
            &format!(" {}", ensure_sentence_period(&note)),
            regular,
        );
    }

    atoms
}

fn append_month_year(
    atoms: &mut Vec<InlineAtom>,
    month: &str,
    year: &str,
    style: TextStyle,
    span: SpanId,
) {
    let text = match (month.is_empty(), year.is_empty()) {
        (true, true) => return,
        (false, true) => format!(", {month}"),
        (true, false) => format!(", {year}"),
        (false, false) => format!(", {month} {year}"),
    };
    if let Some(InlineAtom::Text {
        text: prev,
        style: prev_st,
        ..
    }) = atoms.last_mut()
        && *prev_st == style
    {
        prev.push_str(&text);
    } else {
        atoms.push(InlineAtom::Text { text, style, span });
    }
}

fn ensure_sentence_period(s: &str) -> String {
    let t = s.trim();
    if t.ends_with('.') || t.ends_with('?') || t.ends_with('!') {
        t.to_owned()
    } else {
        format!("{t}.")
    }
}

fn ends_with_sentence_punct(atoms: &[InlineAtom]) -> bool {
    atoms.last().is_some_and(|a| match a {
        InlineAtom::Text { text, .. } => {
            text.ends_with('.') || text.ends_with('?') || text.ends_with('!')
        }
        _ => false,
    })
}

fn normalize_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn plain_text(atoms: &[InlineAtom]) -> String {
        let mut out = String::new();
        for a in atoms {
            if let InlineAtom::Text { text, .. } = a {
                out.push_str(text);
            }
        }
        out
    }

    #[test]
    fn parses_all_entry_types_strings_concat_accents_and_comments() {
        let fid = FileId::from_raw(7);
        let bib = r#"
Some stray comment text outside entries.
@comment{This entire block is ignored {with nested braces}.}
@preamble{ "Compiled by " # "HotLaTeX" }
@string{AW = "Addison-" # "Wesley"}
@string{JACM = {Journal of the ACM}}

@ARTICLE{knuth1984,
  author = "Donald Ervin Knuth",
  title = {The {TeX}book},
  publisher = AW,
  year = 1984,
  edition = "First",
}

@InProceedings{lamport1994,
  author = {Lamport, Leslie and G\"odel, Kurt and others},
  title = {Incremental {LaTeX} -- Notes --- Draft},
  booktitle = {Proceedings of {POPL} '94},
  pages = {10--25},
  year = 1994,
}

@conference{conf2020,
  author = {Jos\'e Pe\~na and Fran\c{c}ois Muller},
  title = {Conference Paper},
  booktitle = {Conf. Series},
  year = 2020,
}

@book{book2021,
  editor = {Ada Lovelace},
  title = {Analytical Engines},
  publisher = {Royal Press},
  year = 2021,
}

@incollection{incol2022,
  author = {Alan Turing},
  editor = {Alonzo Church},
  title = {Computability},
  booktitle = {Foundations},
  publisher = {MIT Press},
  pages = {1--20},
  year = 2022,
}

@phdthesis{phd2023,
  author = {Grace Hopper},
  title = {Compilers},
  school = {Yale University},
  year = 2023,
}

@mastersthesis{ms2024,
  author = {Claude Shannon},
  title = {Relay Circuits},
  school = {MIT},
  year = 2024,
}

@techreport{tr2025,
  author = {John Backus},
  title = {Fortran Spec},
  institution = {IBM},
  number = {RJ-101},
  year = 2025,
}

@misc{misc2026,
  author = {Linus Torvalds},
  title = {Git Notes},
  howpublished = {Online},
  year = 2026,
}

@unpublished{unpub2026,
  author = {Tim Berners-Lee},
  title = {Mesh Draft},
  note = {Preprint},
  year = 2026,
}

@article{art1999,
  author = {Schr\"odinger, Erwin},
  title = {Wave Mechanics},
  journal = JACM,
  volume = 46,
  number = 2,
  pages = {100--120},
  month = jan,
  year = 1999,
}
"#;
        let parsed = parse_bib_source(fid, bib);
        assert!(
            parsed.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            parsed.diagnostics
        );
        assert_eq!(parsed.entries.len(), 11);

        let knuth = &parsed.entries[0];
        assert_eq!(knuth.entry_type, BibEntryType::Article);
        assert_eq!(knuth.field("publisher"), "Addison-Wesley");
        assert_eq!(knuth.field("year"), "1984");

        let lamport = &parsed.entries[1];
        assert_eq!(lamport.entry_type, BibEntryType::InProceedings);
        let names = parse_name_list(lamport.field("author"));
        assert_eq!(names.len(), 3);
        assert_eq!(names[0].first, "Leslie");
        assert_eq!(names[0].last, "Lamport");
        assert_eq!(names[1].last, "Gödel");
        assert!(names[2].is_others);
        assert_eq!(
            format_name_list(&names, false),
            "Leslie Lamport, Kurt Gödel et al."
        );
        assert_eq!(
            decode_latex_accents(lamport.field("title")),
            "Incremental LaTeX \u{2013} Notes \u{2014} Draft"
        );

        let conf = &parsed.entries[2];
        assert_eq!(conf.entry_type, BibEntryType::Conference);
        let conf_names = parse_name_list(conf.field("author"));
        assert_eq!(
            format_name_list(&conf_names, false),
            "José Peña and François Muller"
        );
        assert_eq!(format_name_list(&conf_names, true), "J. Peña and F. Muller");

        let art = &parsed.entries[10];
        assert_eq!(art.field("journal"), "Journal of the ACM");
        assert_eq!(art.field("month"), "January");
        assert_eq!(decode_latex_accents(art.field("pages")), "100\u{2013}120");
    }

    #[test]
    fn all_four_styles_and_alpha_disambiguation() {
        let fid = FileId::from_raw(1);
        let bib = r#"
@article{zebra2020,
  author = {Zebra, Alice},
  title = {Zebra Paper},
  journal = {Z Journal},
  year = 2020,
}
@book{knuth1984a,
  author = {Donald Ervin Knuth},
  title = {First Book},
  publisher = {AW},
  year = 1984,
}
@book{knuth1984b,
  author = {Donald Ervin Knuth},
  title = {Second Book},
  publisher = {AW},
  year = 1984,
}
"#;
        let parsed = Arc::new(parse_bib_source(fid, bib));
        let db = BibDatabase::from_parsed_files(&[parsed]);
        let cited = vec![
            "zebra2020".to_owned(),
            "knuth1984b".to_owned(),
            "knuth1984a".to_owned(),
        ];

        // plain: sorted alphabetically -> knuth1984a [1], knuth1984b [2], zebra2020 [3]
        let plain = build_bibliography(&db, &cited, false, BibStyle::Plain, 10.0, SpanId::DETACHED);
        assert_eq!(plain.entries[0].key_lower, "knuth1984a");
        assert_eq!(plain.entries[0].label, "1");
        assert!(plain_text(&plain.entries[0].atoms).contains("Donald Ervin Knuth."));
        assert_eq!(plain.entries[1].key_lower, "knuth1984b");
        assert_eq!(plain.entries[2].key_lower, "zebra2020");
        assert_eq!(plain.entries[2].label, "3");

        // unsrt: ordered by citation order -> zebra2020 [1], knuth1984b [2], knuth1984a [3]
        let unsrt = build_bibliography(&db, &cited, false, BibStyle::Unsrt, 10.0, SpanId::DETACHED);
        assert_eq!(unsrt.entries[0].key_lower, "zebra2020");
        assert_eq!(unsrt.entries[1].key_lower, "knuth1984b");
        assert_eq!(unsrt.entries[2].key_lower, "knuth1984a");

        // abbrv: abbreviated first names
        let abbrv = build_bibliography(&db, &cited, false, BibStyle::Abbrv, 10.0, SpanId::DETACHED);
        assert!(plain_text(&abbrv.entries[0].atoms).contains("D. E. Knuth."));
        assert!(plain_text(&abbrv.entries[2].atoms).contains("A. Zebra."));

        // alpha: [Knu84a], [Knu84b], [Zeb20]
        let alpha = build_bibliography(&db, &cited, false, BibStyle::Alpha, 10.0, SpanId::DETACHED);
        assert_eq!(alpha.entries[0].label, "Knu84a");
        assert_eq!(alpha.entries[1].label, "Knu84b");
        assert_eq!(alpha.entries[2].label, "Zeb20");
    }

    #[test]
    fn doubling_string_expansion_is_capped_with_a_warning() {
        let fid = FileId::from_raw(43);
        // Each level doubles the previous one: 2^20 bytes if expanded in full.
        let mut bib = String::from("@string{s0 = \"x\"}\n");
        for i in 1..=20 {
            bib.push_str(&format!(
                "@string{{s{i} = s{prev} # s{prev}}}\n",
                prev = i - 1
            ));
        }
        bib.push_str("@article{big, title = s20, year = 2020}\n");
        let parsed = parse_bib_source(fid, &bib);
        let entry = parsed.entries.iter().find(|e| e.key_lower == "big");
        let title = entry
            .and_then(|e| e.fields.get("title"))
            .map_or(0, String::len);
        assert!(
            title > 0 && title <= MAX_STRING_VALUE_LEN,
            "title length {title}"
        );
        assert!(parsed.diagnostics.iter().any(|d| {
            d.code == DiagnosticCode::MacroRecursionLimit && d.message.contains("truncated")
        }));
    }

    #[test]
    fn circular_string_duplicate_keys_and_syntax_errors_report_locations_without_panicking() {
        let fid = FileId::from_raw(42);
        let bib = r#"
@string{a = b}
@string{b = a}
@article{dup1,
  author = {Alice},
  title = {One},
  year = 2020,
}
@article{dup1,
  author = {Bob},
  title = {Duplicate},
  year = 2021,
}
@book{broken,
  title = a,
  author = "Unclosed quote,
}
"#;
        let parsed = parse_bib_source(fid, bib);
        assert_eq!(parsed.entries.len(), 2); // dup1 (first) + broken (recovered!)
        assert!(parsed.diagnostics.iter().any(|d| {
            d.location.is_some_and(|l| l.file_id == fid) && d.message.contains("duplicate")
        }));
        assert!(parsed.diagnostics.iter().any(|d| {
            d.location.is_some_and(|l| l.file_id == fid) && d.code == DiagnosticCode::UnclosedGroup
        }));
        assert!(parsed.diagnostics.iter().any(|d| {
            d.location.is_some_and(|l| l.file_id == fid)
                && d.code == DiagnosticCode::MacroRecursionLimit
        }));
    }
}
