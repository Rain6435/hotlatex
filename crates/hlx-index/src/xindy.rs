//! Native Rust implementation of core `xindy` functionality.
//!
//! Supports `.xdy` style parsing (letter groups, sort rules, merge rules, markup directives,
//! and `(require "lang/...")` locale detection), raw xindy `(indexentry ...)` files produced by
//! `glossaries`, and LaTeX `\indexentry` / `\glossaryentry` files produced by `imakeidx`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use thiserror::Error;

use crate::collate::{
    CollationLocale, LocationKind, fold_for_sort, format_location_list, letter_group_heading,
    split_key_encap, split_sort_actual, split_unescaped, take_braced, wrap_encap,
};

/// Errors produced while parsing or running `xindy` sorting.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum XindyError {
    /// Unbalanced parentheses in an `.xdy` file or raw xindy `(indexentry ...)` file.
    #[error("unbalanced parentheses in xindy input near byte offset {offset}")]
    UnbalancedParens { offset: usize },
    /// Unterminated string literal in an `.xdy` file or raw xindy input.
    #[error("unterminated string literal in xindy input near byte offset {offset}")]
    UnterminatedString { offset: usize },
    /// Malformed LaTeX `\indexentry` or `\glossaryentry` line.
    #[error("line {line}: malformed index/glossary entry")]
    MalformedEntry { line: usize },
}

/// Output mode when no explicit `.xdy` markup overrides are supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XindyMode {
    /// Standard LaTeX index (`\begin{theindex} ... \end{theindex}`).
    #[default]
    Index,
    /// `glossaries` output (`\glossarysection` / `\begin{theglossary} ... \end{theglossary}`).
    Glossary,
}

/// Options controlling native `xindy` execution.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XindyOptions {
    /// Collation locale override; when `None`, inferred from `.xdy` `(require "lang/...")` or `General`.
    pub locale: Option<CollationLocale>,
    /// Output style fallback when `.xdy` does not specify `markup-index`.
    pub mode: XindyMode,
    /// Minimum consecutive span to collapse into a range (TeX Live default is usually 2 or 3).
    pub min_range_length: Option<usize>,
    /// Whether to emit letter group headings.
    pub emit_letter_groups: bool,
}

impl XindyOptions {
    /// Creates options tuned for `glossaries` with the `xindy` option.
    #[must_use]
    pub fn glossary() -> Self {
        Self {
            locale: None,
            mode: XindyMode::Glossary,
            min_range_length: Some(3),
            emit_letter_groups: true,
        }
    }

    /// Creates options tuned for `imakeidx` with the `xindy` option.
    #[must_use]
    pub fn index() -> Self {
        Self {
            locale: None,
            mode: XindyMode::Index,
            min_range_length: Some(3),
            emit_letter_groups: false,
        }
    }
}

/// Custom letter group declared via `(define-letter-group ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LetterGroup {
    pub name: String,
    pub prefixes: Vec<String>,
    pub after: Option<String>,
    pub before: Option<String>,
}

/// Parsed subset of a `.xdy` style file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XdyStyle {
    /// Locale inferred from `(require "lang/...")` directives.
    pub locale: Option<CollationLocale>,
    /// Literal `(sort-rule "from" "to")` mappings applied before locale folding.
    pub sort_rules: Vec<(String, String)>,
    /// Literal `(merge-rule "from" "to")` mappings applied to merge keys.
    pub merge_rules: Vec<(String, String)>,
    /// Custom letter groups defined in the `.xdy` file.
    pub letter_groups: Vec<LetterGroup>,
    /// Index open/close markup from `(markup-index ...)`.
    pub index_open: Option<String>,
    pub index_close: Option<String>,
    /// Letter group heading open/close markup from `(markup-letter-group ...)`.
    pub group_open_head: Option<String>,
    pub group_close_head: Option<String>,
    /// Location range separator from `(markup-range :sep ...)`.
    pub range_sep: Option<String>,
    /// Location list separator from `(markup-locref-list :sep ...)`.
    pub locref_list_sep: Option<String>,
    /// Per-depth `(markup-indexentry :open ... :close ... :depth N)` overrides.
    pub entry_markup: BTreeMap<usize, (String, String)>,
    /// Per-attribute `(markup-locref :open ... :close ... :attr "...")` overrides.
    pub locref_markup: BTreeMap<String, (String, String)>,
    /// Number of unsupported directives skipped (e.g., regex rules).
    pub skipped_directives: usize,
}

/// Output produced by [`run_xindy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XindyOutput {
    /// Generated `.ind` or `.gls` content.
    pub content: String,
    /// Human-readable transcript log (`.ilg` / `.glg`).
    pub transcript: String,
    /// Number of accepted entries.
    pub entry_count: usize,
    /// Number of warnings recorded during parsing/sorting.
    pub warning_count: usize,
}

/// Minimal S-expression AST for `.xdy` style files and raw xindy index files.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sexp {
    Atom(String),
    Str(String),
    List(Vec<Sexp>),
}

impl Sexp {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) | Self::Atom(s) => Some(s.as_str()),
            Self::List(_) => None,
        }
    }

    fn as_list(&self) -> Option<&[Sexp]> {
        match self {
            Self::List(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

fn parse_sexps(input: &str) -> Result<Vec<Sexp>, XindyError> {
    let mut stack: Vec<Vec<Sexp>> = Vec::new();
    let mut top: Vec<Sexp> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let ch = bytes[i];
        match ch {
            b';' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
            }
            b'(' => {
                stack.push(std::mem::take(&mut top));
                i += 1;
            }
            b')' => {
                let list = Sexp::List(std::mem::take(&mut top));
                let Some(mut parent) = stack.pop() else {
                    return Err(XindyError::UnbalancedParens { offset: i });
                };
                parent.push(list);
                top = parent;
                i += 1;
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut val = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let slice = &input[i..];
                    let Some(c) = slice.chars().next() else {
                        break;
                    };
                    if c == '\\' {
                        i += c.len_utf8();
                        if let Some(next_c) = input[i..].chars().next() {
                            val.push(next_c);
                            i += next_c.len_utf8();
                        }
                    } else if c == '"' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        val.push(c);
                        i += c.len_utf8();
                    }
                }
                if !closed {
                    return Err(XindyError::UnterminatedString { offset: start });
                }
                top.push(Sexp::Str(val));
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')' | b'"' | b';'
                    )
                {
                    i += 1;
                }
                top.push(Sexp::Atom(input[start..i].to_owned()));
            }
        }
    }

    if !stack.is_empty() {
        return Err(XindyError::UnbalancedParens {
            offset: input.len(),
        });
    }
    Ok(top)
}

/// Decodes xindy tilde escapes in markup strings (`~n`, `~t`, `~"`, `~b`, `~~`, `~e`).
fn decode_xindy_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('b') => out.push('\\'),
                Some('~') => out.push('~'),
                Some('e') => {}
                Some(other) => {
                    out.push('~');
                    out.push(other);
                }
                None => out.push('~'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Extracts keyword argument value (e.g., `:open "..."`) from an S-expression slice.
fn kw_str<'a>(items: &'a [Sexp], keyword: &str) -> Option<&'a str> {
    let mut iter = items.iter();
    while let Some(item) = iter.next() {
        if item.as_str() == Some(keyword) {
            return iter.next().and_then(Sexp::as_str);
        }
    }
    None
}

fn kw_list<'a>(items: &'a [Sexp], keyword: &str) -> Option<&'a [Sexp]> {
    let mut iter = items.iter();
    while let Some(item) = iter.next() {
        if item.as_str() == Some(keyword) {
            return iter.next().and_then(Sexp::as_list);
        }
    }
    None
}

fn kw_flag(items: &[Sexp], keyword: &str) -> bool {
    items.iter().any(|item| item.as_str() == Some(keyword))
}

/// Parses a `.xdy` style file into [`XdyStyle`].
pub fn parse_xdy(source: &str) -> Result<XdyStyle, XindyError> {
    let forms = parse_sexps(source)?;
    let mut style = XdyStyle::default();

    for form in forms {
        let Some(items) = form.as_list() else {
            continue;
        };
        let Some(head) = items.first().and_then(Sexp::as_str) else {
            continue;
        };
        match head {
            "require" => {
                if let Some(path) = items.get(1).and_then(Sexp::as_str)
                    && path.contains("lang/")
                    && style.locale.is_none()
                {
                    style.locale = Some(CollationLocale::from_name(path));
                }
            }
            "sort-rule" => {
                if kw_flag(&items[1..], ":bregexp") || kw_flag(&items[1..], ":eregexp") {
                    style.skipped_directives += 1;
                    continue;
                }
                if let (Some(from), Some(to)) = (
                    items.get(1).and_then(Sexp::as_str),
                    items.get(2).and_then(Sexp::as_str),
                ) {
                    style.sort_rules.push((from.to_owned(), to.to_owned()));
                }
            }
            "merge-rule" => {
                if kw_flag(&items[1..], ":bregexp") || kw_flag(&items[1..], ":eregexp") {
                    style.skipped_directives += 1;
                    continue;
                }
                if let (Some(from), Some(to)) = (
                    items.get(1).and_then(Sexp::as_str),
                    items.get(2).and_then(Sexp::as_str),
                ) {
                    style.merge_rules.push((from.to_owned(), to.to_owned()));
                }
            }
            "define-letter-group" => {
                if let Some(name) = items.get(1).and_then(Sexp::as_str) {
                    let prefixes = kw_list(&items[2..], ":prefixes")
                        .map(|list| {
                            list.iter()
                                .filter_map(Sexp::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    let after = kw_str(&items[2..], ":after").map(str::to_owned);
                    let before = kw_str(&items[2..], ":before").map(str::to_owned);
                    style.letter_groups.push(LetterGroup {
                        name: name.to_owned(),
                        prefixes,
                        after,
                        before,
                    });
                }
            }
            "markup-index" => {
                if let Some(open) = kw_str(&items[1..], ":open") {
                    style.index_open = Some(decode_xindy_escapes(open));
                }
                if let Some(close) = kw_str(&items[1..], ":close") {
                    style.index_close = Some(decode_xindy_escapes(close));
                }
            }
            "markup-letter-group" => {
                if let Some(open) = kw_str(&items[1..], ":open-head") {
                    style.group_open_head = Some(decode_xindy_escapes(open));
                }
                if let Some(close) = kw_str(&items[1..], ":close-head") {
                    style.group_close_head = Some(decode_xindy_escapes(close));
                }
            }
            "markup-range" => {
                if let Some(sep) = kw_str(&items[1..], ":sep") {
                    style.range_sep = Some(decode_xindy_escapes(sep));
                }
            }
            "markup-locref-list" => {
                if let Some(sep) = kw_str(&items[1..], ":sep") {
                    style.locref_list_sep = Some(decode_xindy_escapes(sep));
                }
            }
            "markup-indexentry" => {
                let depth = kw_str(&items[1..], ":depth")
                    .and_then(|d| d.parse::<usize>().ok())
                    .unwrap_or(0);
                let open = kw_str(&items[1..], ":open")
                    .map(decode_xindy_escapes)
                    .unwrap_or_default();
                let close = kw_str(&items[1..], ":close")
                    .map(decode_xindy_escapes)
                    .unwrap_or_default();
                style.entry_markup.insert(depth, (open, close));
            }
            "markup-locref" => {
                if let Some(attr) = kw_str(&items[1..], ":attr") {
                    let open = kw_str(&items[1..], ":open")
                        .map(decode_xindy_escapes)
                        .unwrap_or_default();
                    let close = kw_str(&items[1..], ":close")
                        .map(decode_xindy_escapes)
                        .unwrap_or_default();
                    style.locref_markup.insert(attr.to_owned(), (open, close));
                }
            }
            _ => {}
        }
    }

    Ok(style)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeMarker {
    None,
    Open,
    Close,
}

#[derive(Debug, Clone)]
struct XindyEntry {
    /// Hierarchy of `(sort_key, display_text)` levels.
    levels: Vec<(String, String)>,
    locref: String,
    attr: String,
    range: RangeMarker,
    xref: Option<(String, String)>,
}

/// Parses either raw xindy `(indexentry ...)` input or LaTeX `\indexentry`/`\glossaryentry` lines.
fn parse_entries(input: &str) -> Result<Vec<XindyEntry>, XindyError> {
    let trimmed = input.trim_start();
    if trimmed.starts_with("(indexentry")
        || trimmed.starts_with(';') && input.contains("(indexentry")
    {
        parse_raw_xindy_entries(input)
    } else {
        parse_latex_entries(input)
    }
}

fn parse_raw_xindy_entries(input: &str) -> Result<Vec<XindyEntry>, XindyError> {
    let forms = parse_sexps(input)?;
    let mut entries = Vec::new();
    for form in forms {
        let Some(items) = form.as_list() else {
            continue;
        };
        if items.first().and_then(Sexp::as_str) != Some("indexentry") {
            continue;
        }
        let Some(tkey) = kw_list(&items[1..], ":tkey") else {
            continue;
        };
        let mut levels = Vec::new();
        for level in tkey {
            match level {
                Sexp::List(pair) => {
                    let sort = pair
                        .first()
                        .and_then(Sexp::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let display = pair
                        .get(1)
                        .and_then(Sexp::as_str)
                        .unwrap_or(&sort)
                        .to_owned();
                    levels.push((sort, display));
                }
                Sexp::Str(s) | Sexp::Atom(s) => {
                    levels.push((s.clone(), s.clone()));
                }
            }
        }
        if levels.is_empty() {
            continue;
        }

        let locref = kw_str(&items[1..], ":locref")
            .map(strip_outer_empty_braces)
            .unwrap_or_default();
        let attr = kw_str(&items[1..], ":attr").unwrap_or_default().to_owned();
        let range = if kw_flag(&items[1..], ":open-range") {
            RangeMarker::Open
        } else if kw_flag(&items[1..], ":close-range") {
            RangeMarker::Close
        } else {
            RangeMarker::None
        };
        let xref = kw_list(&items[1..], ":xref").map(|xs| {
            let kind = xs
                .first()
                .and_then(Sexp::as_str)
                .unwrap_or("see")
                .to_owned();
            let target = xs
                .get(1)
                .and_then(Sexp::as_str)
                .unwrap_or_default()
                .to_owned();
            (kind, target)
        });

        entries.push(XindyEntry {
            levels,
            locref,
            attr,
            range,
            xref,
        });
    }
    Ok(entries)
}

/// Strips the leading `{}` prefix xindy/glossaries sometimes writes in `:locref "{}{1}"`.
fn strip_outer_empty_braces(raw: &str) -> String {
    let s = raw.trim();
    if let Some(after_empty) = s.strip_prefix("{}")
        && let Some((inner, rest)) = take_braced(after_empty)
        && rest.trim().is_empty()
    {
        return inner.to_owned();
    }
    if let Some((inner, rest)) = take_braced(s)
        && rest.trim().is_empty()
    {
        return inner.to_owned();
    }
    s.to_owned()
}

fn parse_latex_entries(input: &str) -> Result<Vec<XindyEntry>, XindyError> {
    let mut entries = Vec::new();
    for (zero_idx, raw_line) in input.lines().enumerate() {
        let line_no = zero_idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('%') {
            continue;
        }
        let rest = if let Some(r) = line.strip_prefix("\\indexentry") {
            r
        } else if let Some(r) = line.strip_prefix("\\glossaryentry") {
            r
        } else {
            continue;
        };
        let Some((raw_key, after_key)) = take_braced(rest) else {
            return Err(XindyError::MalformedEntry { line: line_no });
        };
        let Some((page, _)) = take_braced(after_key) else {
            return Err(XindyError::MalformedEntry { line: line_no });
        };

        let (key, raw_encap) = split_key_encap(raw_key);
        let (range, encap) = if let Some(r) = raw_encap.strip_prefix('(') {
            (RangeMarker::Open, r.to_owned())
        } else if let Some(r) = raw_encap.strip_prefix(')') {
            (RangeMarker::Close, r.to_owned())
        } else {
            (RangeMarker::None, raw_encap)
        };
        let levels = split_unescaped(&key, '!')
            .into_iter()
            .take(3)
            .map(|lvl| split_sort_actual(&lvl))
            .collect::<Vec<_>>();
        if levels.is_empty() {
            continue;
        }

        entries.push(XindyEntry {
            levels,
            locref: page.trim().to_owned(),
            attr: encap,
            range,
            xref: None,
        });
    }
    Ok(entries)
}

fn apply_rules(input: &str, rules: &[(String, String)]) -> String {
    let mut out = input.to_owned();
    for (from, to) in rules {
        if !from.is_empty() {
            out = out.replace(from, to);
        }
    }
    out
}

fn resolve_letter_group(
    sort_key: &str,
    locale: CollationLocale,
    style: &XdyStyle,
) -> (usize, String) {
    let folded = fold_for_sort(&apply_rules(sort_key, &style.sort_rules), locale);
    if !style.letter_groups.is_empty() {
        for (idx, group) in style.letter_groups.iter().enumerate() {
            for prefix in &group.prefixes {
                let p_folded = fold_for_sort(prefix, locale);
                if (!p_folded.is_empty() && folded.starts_with(&p_folded))
                    || (!prefix.is_empty() && sort_key.starts_with(prefix))
                {
                    return (idx, group.name.clone());
                }
            }
        }
        // Fallback: place unmatched entries in a trailing "default" group or heading.
        return (
            style.letter_groups.len(),
            letter_group_heading(sort_key, locale),
        );
    }
    let heading = letter_group_heading(sort_key, locale);
    let rank = if heading == "Symbols" {
        0
    } else if heading == "Numbers" {
        1
    } else {
        2
    };
    (rank, heading)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SortKey {
    folded: String,
    lower: String,
    exact: String,
}

impl SortKey {
    fn new(raw: &str, locale: CollationLocale, style: &XdyStyle) -> Self {
        let merged = apply_rules(raw, &style.merge_rules);
        let ruled = apply_rules(&merged, &style.sort_rules);
        Self {
            folded: fold_for_sort(&ruled, locale),
            lower: merged.to_lowercase(),
            exact: merged,
        }
    }
}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.folded
            .cmp(&other.folded)
            .then_with(|| self.lower.cmp(&other.lower))
            .then_with(|| self.exact.cmp(&other.exact))
    }
}

impl PartialOrd for SortKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Default)]
struct XindyNode {
    display: String,
    locations: Vec<(String, String, RangeMarker)>,
    xrefs: Vec<(String, String)>,
    children: BTreeMap<SortKey, XindyNode>,
}

/// Runs native `xindy` sorting and formatting on `raw_entries` with optional `.xdy` style text.
pub fn run_xindy(
    raw_entries: &str,
    xdy_source: Option<&str>,
    options: &XindyOptions,
) -> Result<XindyOutput, XindyError> {
    let style = match xdy_source {
        Some(src) => parse_xdy(src)?,
        None => XdyStyle::default(),
    };
    let locale = options
        .locale
        .or(style.locale)
        .unwrap_or(CollationLocale::General);
    let entries = parse_entries(raw_entries)?;
    let entry_count = entries.len();
    let warning_count = style.skipped_directives;

    // Build sorted tree grouped by letter group.
    let mut groups: BTreeMap<(usize, String), BTreeMap<SortKey, XindyNode>> = BTreeMap::new();
    for entry in &entries {
        let (first_sort, _) = &entry.levels[0];
        let group_key = resolve_letter_group(first_sort, locale, &style);
        let group_map = groups.entry(group_key).or_default();

        let mut cur_map = group_map;
        for (depth, (sort, display)) in entry.levels.iter().enumerate() {
            let key = SortKey::new(sort, locale, &style);
            let node = cur_map.entry(key).or_insert_with(|| XindyNode {
                display: display.clone(),
                locations: Vec::new(),
                xrefs: Vec::new(),
                children: BTreeMap::new(),
            });
            if depth + 1 == entry.levels.len() {
                if let Some(ref xref) = entry.xref {
                    node.xrefs.push(xref.clone());
                } else if !entry.locref.is_empty() {
                    node.locations
                        .push((entry.locref.clone(), entry.attr.clone(), entry.range));
                }
            }
            cur_map = &mut node.children;
        }
    }

    let range_sep = style.range_sep.as_deref().unwrap_or("--");
    let list_sep = style.locref_list_sep.as_deref().unwrap_or(", ");
    let min_span = options.min_range_length.unwrap_or(3);

    let (default_open, default_close) = match options.mode {
        XindyMode::Index => ("\\begin{theindex}\n\n", "\n\\end{theindex}\n"),
        XindyMode::Glossary => (
            "\\glossarysection[\\glossarytoctitle]{\\glossarytitle}\\glossarypreamble\n\\begin{theglossary}\\glossaryheader\n",
            "\\end{theglossary}\\glossarypostamble\n",
        ),
    };
    let mut out = String::new();
    out.push_str(style.index_open.as_deref().unwrap_or(default_open));

    let mut is_first_group = true;
    for ((_, heading), nodes) in &groups {
        if !is_first_group {
            match options.mode {
                XindyMode::Index => out.push_str("\n  \\indexspace\n\n"),
                XindyMode::Glossary => out.push('\n'),
            }
        }
        is_first_group = false;

        if let (Some(open), Some(close)) = (&style.group_open_head, &style.group_close_head) {
            out.push_str(open);
            out.push_str(heading);
            out.push_str(close);
        } else if options.emit_letter_groups {
            match options.mode {
                XindyMode::Glossary => {
                    out.push_str(&format!("\\glsgroupheading{{{heading}}}\\relax\n"));
                }
                XindyMode::Index => {
                    out.push_str(&format!("  \\textbf{{{heading}}}\\nopagebreak\n"));
                }
            }
        }

        for node in nodes.values() {
            emit_xindy_node(
                node,
                0,
                &style,
                options.mode,
                range_sep,
                list_sep,
                min_span,
                &mut out,
            );
        }
    }

    out.push_str(style.index_close.as_deref().unwrap_or(default_close));

    let mut transcript = format!(
        "This is hotlatex-xindy (native Rust engine).\n\
         Locale: {locale:?}\n\
         Entries accepted: {entry_count}\n"
    );
    if warning_count > 0 {
        transcript.push_str(&format!(
            "WARNING: skipped {warning_count} unsupported regex rule(s) in .xdy style.\n"
        ));
    }

    Ok(XindyOutput {
        content: out,
        transcript,
        entry_count,
        warning_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_xindy_node(
    node: &XindyNode,
    depth: usize,
    style: &XdyStyle,
    mode: XindyMode,
    range_sep: &str,
    list_sep: &str,
    min_span: usize,
    out: &mut String,
) {
    let loc_str = format_xindy_locations(&node.locations, style, range_sep, list_sep, min_span);
    let xref_str = node
        .xrefs
        .iter()
        .map(|(kind, target)| format!("\\{kind}{{{target}}}"))
        .collect::<Vec<_>>()
        .join(list_sep);

    let combined = match (loc_str.is_empty(), xref_str.is_empty()) {
        (true, true) => String::new(),
        (false, true) => loc_str,
        (true, false) => xref_str,
        (false, false) => format!("{loc_str}{list_sep}{xref_str}"),
    };

    if let Some((open, close)) = style.entry_markup.get(&depth) {
        out.push_str(open);
        out.push_str(&node.display);
        if !combined.is_empty() {
            out.push_str(list_sep);
            out.push_str(&combined);
        }
        out.push_str(close);
    } else {
        match mode {
            XindyMode::Index => {
                let prefix = match depth {
                    0 => "  \\item ",
                    1 => "    \\subitem ",
                    _ => "      \\subsubitem ",
                };
                out.push_str(prefix);
                out.push_str(&node.display);
                if !combined.is_empty() {
                    out.push_str(", ");
                    out.push_str(&combined);
                }
                out.push('\n');
            }
            XindyMode::Glossary => {
                let prefix = match depth {
                    0 => "\\glossentry{",
                    _ => "\\subglossentry{",
                };
                if depth == 0 {
                    out.push_str(prefix);
                    out.push_str(&node.display);
                    out.push_str("}{");
                    out.push_str(&combined);
                    out.push_str("}\n");
                } else {
                    out.push_str(prefix);
                    out.push_str(&format!("{depth}}}{{{}}}{{{combined}}}\n", node.display));
                }
            }
        }
    }

    for child in node.children.values() {
        emit_xindy_node(
            child,
            depth + 1,
            style,
            mode,
            range_sep,
            list_sep,
            min_span,
            out,
        );
    }
}

fn format_xindy_locations(
    raw: &[(String, String, RangeMarker)],
    style: &XdyStyle,
    range_sep: &str,
    list_sep: &str,
    min_span: usize,
) -> String {
    let mut sorted = raw.to_vec();
    sorted.sort_by(|a, b| {
        LocationKind::parse(&a.0)
            .cmp(&LocationKind::parse(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });

    let mut ranges: Vec<(LocationKind, String)> = Vec::new();
    let mut normals: Vec<(String, String)> = Vec::new();
    let mut open_stack: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (loc, attr, marker) in sorted {
        match marker {
            RangeMarker::Open => {
                open_stack.entry(attr).or_default().push(loc);
            }
            RangeMarker::Close => {
                if let Some(starts) = open_stack.get_mut(&attr)
                    && let Some(start) = starts.pop()
                {
                    let text = if start == loc {
                        start
                    } else {
                        format!("{start}{range_sep}{loc}")
                    };
                    ranges.push((LocationKind::parse(&loc), wrap_attr(&text, &attr, style)));
                } else {
                    normals.push((loc, attr));
                }
            }
            RangeMarker::None => {
                normals.push((loc, attr));
            }
        }
    }
    for (attr, starts) in open_stack {
        for start in starts {
            normals.push((start, attr.clone()));
        }
    }

    normals.sort_by(|a, b| {
        LocationKind::parse(&a.0)
            .cmp(&LocationKind::parse(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    normals.dedup();

    // If custom markup-locref rules exist, render each directly; otherwise reuse range folding.
    let normal_str = if style.locref_markup.is_empty() {
        format_location_list(&normals, range_sep, list_sep, min_span)
    } else {
        let mut parts = Vec::new();
        let mut i = 0;
        while i < normals.len() {
            let (ref start_loc, ref attr) = normals[i];
            let mut end = i;
            while end + 1 < normals.len() && normals[end + 1].1 == *attr {
                let c = LocationKind::parse(&normals[end].0);
                let n = LocationKind::parse(&normals[end + 1].0);
                if c.is_consecutive_before(&n) {
                    end += 1;
                } else {
                    break;
                }
            }
            if end - i + 1 >= min_span {
                let text = format!("{start_loc}{range_sep}{}", normals[end].0);
                parts.push(wrap_attr(&text, attr, style));
                i = end + 1;
            } else {
                parts.push(wrap_attr(start_loc, attr, style));
                i += 1;
            }
        }
        parts.join(list_sep)
    };

    if ranges.is_empty() {
        return normal_str;
    }
    ranges.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut all = Vec::new();
    if !normal_str.is_empty() {
        all.push(normal_str);
    }
    for (_, r) in ranges {
        all.push(r);
    }
    all.join(list_sep)
}

fn wrap_attr(loc: &str, attr: &str, style: &XdyStyle) -> String {
    if let Some((open, close)) = style.locref_markup.get(attr) {
        format!("{open}{loc}{close}")
    } else {
        wrap_encap(loc, attr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xdy_style_directives_and_locale() {
        let xdy = r#"
; generated by glossaries
(require "lang/german/din5007-utf8.xdy")
(define-letter-group "glssymbols" :prefixes ("sym-") :before "A")
(sort-rule "ß" "ss")
(sort-rule "foo" "bar" :bregexp)
(markup-index :open "\\begin{theglossary}~n" :close "\\end{theglossary}~n")
(markup-letter-group :open-head "\\glsgroupheading{" :close-head "}~n")
(markup-range :sep "--")
(markup-locref :open "\\textbf{" :close "}" :attr "pagetextbf")
"#;
        let style = parse_xdy(xdy).unwrap();
        assert_eq!(style.locale, Some(CollationLocale::German));
        assert_eq!(style.letter_groups.len(), 1);
        assert_eq!(style.letter_groups[0].name, "glssymbols");
        assert_eq!(style.sort_rules, [("ß".to_owned(), "ss".to_owned())]);
        assert_eq!(style.skipped_directives, 1);
        assert_eq!(style.range_sep.as_deref(), Some("--"));
        assert_eq!(
            style.locref_markup.get("pagetextbf"),
            Some(&("\\textbf{".to_owned(), "}".to_owned()))
        );
    }

    #[test]
    fn sorts_raw_xindy_glossary_entries_with_ranges() {
        let xdy = r#"
(require "lang/english/utf8.xdy")
(markup-locref :open "\\glsnumberformat{" :close "}" :attr "pageglsnumberformat")
"#;
        let glo = r#"
(indexentry :tkey (("zebra" "zebra")) :locref "{}{4}" :attr "pageglsnumberformat")
(indexentry :tkey (("alpha" "alpha")) :locref "{}{1}" :attr "pageglsnumberformat" :open-range)
(indexentry :tkey (("alpha" "alpha")) :locref "{}{3}" :attr "pageglsnumberformat" :close-range)
(indexentry :tkey (("beta" "beta")) :locref "{}{2}" :attr "pageglsnumberformat")
"#;
        let out = run_xindy(glo, Some(xdy), &XindyOptions::glossary()).unwrap();
        assert_eq!(out.entry_count, 4);
        let alpha_pos = out.content.find("alpha").unwrap();
        let beta_pos = out.content.find("beta").unwrap();
        let zebra_pos = out.content.find("zebra").unwrap();
        assert!(alpha_pos < beta_pos && beta_pos < zebra_pos);
        assert!(out.content.contains("\\glsnumberformat{1--3}"));
        assert!(out.content.contains("\\glsgroupheading{A}"));
        assert!(out.content.contains("\\glsgroupheading{Z}"));
    }

    #[test]
    fn sorts_latex_idx_with_locale_collation() {
        let idx = "\
\\indexentry{Zebra}{1}
\\indexentry{Österreich}{2}
\\indexentry{Apfel}{3}
\\indexentry{Osterhase}{4}
";
        // German DIN-5007-1: O/Ö sort together before Z.
        let opts_din = XindyOptions {
            locale: Some(CollationLocale::German),
            ..XindyOptions::index()
        };
        let out_din = run_xindy(idx, None, &opts_din).unwrap();
        let osterhase = out_din.content.find("Osterhase").unwrap();
        let oesterreich = out_din.content.find("Österreich").unwrap();
        let zebra = out_din.content.find("Zebra").unwrap();
        assert!(osterhase < oesterreich && oesterreich < zebra);

        // Swedish: Ö sorts after Z.
        let opts_sv = XindyOptions {
            locale: Some(CollationLocale::Swedish),
            ..XindyOptions::index()
        };
        let out_sv = run_xindy(idx, None, &opts_sv).unwrap();
        let zebra_sv = out_sv.content.find("Zebra").unwrap();
        let oesterreich_sv = out_sv.content.find("Österreich").unwrap();
        assert!(zebra_sv < oesterreich_sv);
    }

    #[test]
    fn rejects_unbalanced_xdy_and_unterminated_string() {
        assert!(matches!(
            parse_xdy("(sort-rule \"a\" \"b\""),
            Err(XindyError::UnbalancedParens { .. })
        ));
        assert!(matches!(
            parse_xdy("(sort-rule \"unterminated)"),
            Err(XindyError::UnterminatedString { .. })
        ));
    }
}
