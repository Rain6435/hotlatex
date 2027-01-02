//! Native Rust implementation of core `bib2gls` functionality.
//!
//! Parses `.aux` `\glsxtr@resource` directives and `\glsxtr@record` entries, reads `.bib`
//! glossary databases (`@entry`, `@abbreviation`, `@acronym`, `@symbol`, `@number`, `@index`,
//! `@dualentry`, `@indexplural`), resolves dependencies and sorting, and emits `.glstex` files
//! compatible with `glossaries-extra`.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use crate::collate::{
    CollationLocale, LocationKind, compare_locale, format_location_list, take_braced,
};

/// Errors produced while running native `bib2gls`.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Bib2GlsError {
    /// Unterminated brace or string inside a `.bib` entry.
    #[error("bib file `{file}`: unterminated entry or delimiter near byte offset {offset}")]
    MalformedBib { file: String, offset: usize },
    /// A resource directive referenced a `.bib` file that could not be loaded.
    #[error("missing glossary bib source `{path}`")]
    MissingBib { path: String },
    /// A caller-supplied content loader returned an error.
    #[error("failed to read `{path}`: {message}")]
    Io { path: String, message: String },
}

/// Entry selection policy matching `bib2gls` `selection={...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionMode {
    /// Include all entries in the `.bib` sources.
    All,
    /// Include only entries recorded in `.aux`.
    RecordedOnly,
    /// Include recorded entries and their `parent`/`see`/`seealso`/`alias` dependencies.
    #[default]
    RecordedAndDeps,
}

/// Sort mode matching `bib2gls` `sort={...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    /// Keep definition order from `.bib` files.
    None,
    /// Order by first occurrence in `.aux` records.
    Use,
    /// Locale-aware alphabetical sort.
    Locale(CollationLocale),
}

impl Default for SortMode {
    fn default() -> Self {
        Self::Locale(CollationLocale::General)
    }
}

/// Parsed `\glsxtr@resource{options}{output}` directive from an `.aux` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceSpec {
    /// Source `.bib` paths (`.bib` appended when omitted).
    pub sources: Vec<String>,
    /// Output `.glstex` path (`.glstex` appended when omitted).
    pub output: String,
    /// Sorting mode requested via `sort={...}`.
    pub sort: SortMode,
    /// Selection policy requested via `selection={...}`.
    pub selection: SelectionMode,
    /// Whether to write location lists (`save-locations={true|false}`).
    pub save_locations: bool,
    /// Optional target glossary type (`type={...}`).
    pub glossary_type: Option<String>,
    /// Optional label prefix (`prefix={...}`).
    pub prefix: Option<String>,
}

/// Parsed `\glsxtr@record{label}{prefix}{counter}{format}{location}` entry from an `.aux` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlsRecord {
    pub label: String,
    pub prefix: String,
    pub counter: String,
    pub format: String,
    pub location: String,
}

/// Parsed glossary data collected from an `.aux` tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuxGlossaryData {
    pub resources: Vec<ResourceSpec>,
    pub records: Vec<GlsRecord>,
    /// Cross-references from `\glsxtr@recordsee{label}{target}`.
    pub see_records: Vec<(String, String)>,
}

/// One parsed entry from a `.bib` glossary database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibEntry {
    /// Lowercase entry type without `@` (e.g., `"entry"`, `"abbreviation"`, `"symbol"`).
    pub entry_type: String,
    /// Entry label/key.
    pub key: String,
    /// Lowercase field name -> unbraced field value.
    pub fields: BTreeMap<String, String>,
}

impl BibEntry {
    /// Returns the effective sort key for this entry.
    #[must_use]
    pub fn sort_key(&self) -> &str {
        for field in ["sort", "name", "short", "symbol", "long"] {
            if let Some(val) = self.fields.get(field)
                && !val.trim().is_empty()
            {
                return val.trim();
            }
        }
        &self.key
    }

    /// Lists entry keys referenced via `parent`, `see`, `seealso`, or `alias`.
    #[must_use]
    pub fn dependencies(&self) -> Vec<String> {
        let mut deps = Vec::new();
        for field in ["parent", "see", "seealso", "alias"] {
            if let Some(val) = self.fields.get(field) {
                for raw in val.split(',') {
                    // `see` may contain optional `[tag]target`.
                    let cleaned = raw
                        .trim()
                        .split_once(']')
                        .map_or_else(|| raw.trim(), |(_, after)| after.trim());
                    if !cleaned.is_empty() {
                        deps.push(cleaned.to_owned());
                    }
                }
            }
        }
        deps
    }
}

/// Output produced by [`run_bib2gls`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bib2GlsOutput {
    /// Map of `.glstex` output path -> generated LaTeX content.
    pub files: BTreeMap<String, String>,
    /// Non-fatal warnings (e.g., missing dependency or unknown entry type).
    pub warnings: Vec<String>,
}

/// Parses `\glsxtr@resource`, `\glsxtr@record`, and `\glsxtr@recordsee` from an `.aux` tree.
pub fn parse_aux<E: std::fmt::Display>(
    root_aux: &str,
    mut contents: impl FnMut(&str) -> Result<Option<Vec<u8>>, E>,
) -> Result<AuxGlossaryData, Bib2GlsError> {
    let mut data = AuxGlossaryData::default();
    let mut waiting = vec![root_aux.to_owned()];
    let mut visited = BTreeSet::new();

    while let Some(path) = waiting.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let bytes = contents(&path)
            .map_err(|err| Bib2GlsError::Io {
                path: path.clone(),
                message: err.to_string(),
            })?
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);

        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("\\@input") {
                if let Some((child, _)) = take_braced(rest) {
                    waiting.push(child.replace('"', ""));
                }
            } else if let Some(rest) = trimmed.strip_prefix("\\glsxtr@resource") {
                if let Some((opts, after_opts)) = take_braced(rest)
                    && let Some((output, _)) = take_braced(after_opts)
                {
                    data.resources.push(parse_resource_spec(opts, output));
                }
            } else if let Some(rest) = trimmed.strip_prefix("\\glsxtr@recordsee") {
                if let Some((label, after_label)) = take_braced(rest)
                    && let Some((target, _)) = take_braced(after_label)
                {
                    data.see_records
                        .push((label.trim().to_owned(), target.trim().to_owned()));
                }
            } else if let Some(rest) = trimmed.strip_prefix("\\glsxtr@record")
                && let Some((label, r1)) = take_braced(rest)
                && let Some((prefix, r2)) = take_braced(r1)
                && let Some((counter, r3)) = take_braced(r2)
                && let Some((format, r4)) = take_braced(r3)
                && let Some((location, _)) = take_braced(r4)
            {
                data.records.push(GlsRecord {
                    label: label.trim().to_owned(),
                    prefix: prefix.trim().to_owned(),
                    counter: counter.trim().to_owned(),
                    format: format.trim().to_owned(),
                    location: location.trim().to_owned(),
                });
            }
        }
    }

    Ok(data)
}

fn parse_resource_spec(opts_str: &str, raw_output: &str) -> ResourceSpec {
    let options = parse_key_values(opts_str);
    let sources = options
        .get("src")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| {
                    if item.contains('.') {
                        item.to_owned()
                    } else {
                        format!("{item}.bib")
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let out_clean = raw_output.trim().replace('"', "");
    let output = if out_clean.ends_with(".glstex") {
        out_clean
    } else {
        format!("{out_clean}.glstex")
    };

    let sort = match options.get("sort").map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref s) if s == "none" || s == "def" => SortMode::None,
        Some(ref s) if s == "use" => SortMode::Use,
        Some(ref s) => SortMode::Locale(CollationLocale::from_name(s)),
        None => SortMode::default(),
    };

    let selection = match options
        .get("selection")
        .map(|s| s.trim().to_ascii_lowercase())
    {
        Some(ref s) if s == "all" => SelectionMode::All,
        Some(ref s) if s == "recorded only" || s == "recorded" => SelectionMode::RecordedOnly,
        _ => SelectionMode::RecordedAndDeps,
    };

    let save_locations = options
        .get("save-locations")
        .is_none_or(|v| !v.trim().eq_ignore_ascii_case("false"));

    ResourceSpec {
        sources,
        output,
        sort,
        selection,
        save_locations,
        glossary_type: options.get("type").cloned().filter(|s| !s.is_empty()),
        prefix: options.get("prefix").cloned().filter(|s| !s.is_empty()),
    }
}

/// Parses comma-separated `key={value}` or `key=value` options respecting nested braces.
fn parse_key_values(input: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut rest = input.trim();
    while !rest.is_empty() {
        rest = rest.trim_start_matches([',', ' ', '\t', '\r', '\n']);
        if rest.is_empty() {
            break;
        }
        let eq_pos = rest.find('=');
        let comma_pos = find_top_level_comma(rest);
        match (eq_pos, comma_pos) {
            (Some(eq), Some(comma)) if eq < comma => {
                let key = rest[..eq].trim().to_ascii_lowercase();
                let val_part = rest[eq + 1..].trim_start();
                let (val, after) = if let Some((inner, rem)) = take_braced(val_part) {
                    (inner.to_owned(), rem)
                } else if let Some(c) = find_top_level_comma(val_part) {
                    (val_part[..c].trim().to_owned(), &val_part[c + 1..])
                } else {
                    (val_part.trim().to_owned(), "")
                };
                map.insert(key, val);
                rest = after;
            }
            (Some(eq), None) => {
                let key = rest[..eq].trim().to_ascii_lowercase();
                let val_part = rest[eq + 1..].trim_start();
                let (val, after) = if let Some((inner, rem)) = take_braced(val_part) {
                    (inner.to_owned(), rem)
                } else {
                    (val_part.trim().to_owned(), "")
                };
                map.insert(key, val);
                rest = after;
            }
            (_, Some(comma)) => {
                let key = rest[..comma].trim().to_ascii_lowercase();
                if !key.is_empty() {
                    map.insert(key, "true".to_owned());
                }
                rest = &rest[comma + 1..];
            }
            (None, None) => {
                let key = rest.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    map.insert(key, "true".to_owned());
                }
                break;
            }
        }
    }
    map
}

fn find_top_level_comma(input: &str) -> Option<usize> {
    let mut depth: usize = 0;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

/// Parses a `.bib` glossary file into a list of [`BibEntry`] values.
pub fn parse_bib(file_name: &str, source: &str) -> Result<Vec<BibEntry>, Bib2GlsError> {
    let mut entries = Vec::new();
    let mut strings: BTreeMap<String, String> = BTreeMap::new();
    let mut pos = 0;
    let bytes = source.as_bytes();

    while pos < bytes.len() {
        let Some(rel_at) = source[pos..].find('@') else {
            break;
        };
        let at_pos = pos + rel_at;
        let after_at = &source[at_pos + 1..];
        let type_len = after_at
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(after_at.len());
        let entry_type = after_at[..type_len].to_ascii_lowercase();
        let after_type = after_at[type_len..].trim_start();

        if entry_type == "comment" {
            // Skip to next line or matching brace.
            if after_type.starts_with('{') {
                let Some((_, rem)) = take_braced(after_type) else {
                    return Err(Bib2GlsError::MalformedBib {
                        file: file_name.to_owned(),
                        offset: at_pos,
                    });
                };
                pos = source.len() - rem.len();
            } else {
                pos = at_pos
                    + 1
                    + type_len
                    + after_at[type_len..]
                        .find('\n')
                        .unwrap_or(after_at.len() - type_len);
            }
            continue;
        }

        let Some((body, rem)) = take_braced(after_type) else {
            return Err(Bib2GlsError::MalformedBib {
                file: file_name.to_owned(),
                offset: at_pos,
            });
        };
        pos = source.len() - rem.len();

        if entry_type == "preamble" {
            continue;
        }
        if entry_type == "string" {
            let kvs = parse_bib_fields(body, &strings);
            for (k, v) in kvs {
                strings.insert(k, v);
            }
            continue;
        }

        let Some(comma_idx) = find_top_level_comma(body) else {
            let key = body.trim().to_owned();
            if !key.is_empty() {
                entries.push(BibEntry {
                    entry_type,
                    key,
                    fields: BTreeMap::new(),
                });
            }
            continue;
        };
        let key = body[..comma_idx].trim().to_owned();
        let fields = parse_bib_fields(&body[comma_idx + 1..], &strings);
        if !key.is_empty() {
            entries.push(BibEntry {
                entry_type,
                key,
                fields,
            });
        }
    }

    Ok(entries)
}

fn parse_bib_fields(input: &str, strings: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let mut rest = input.trim();

    while !rest.is_empty() {
        rest = rest.trim_start_matches([',', ' ', '\t', '\r', '\n']);
        if rest.is_empty() {
            break;
        }
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let name = rest[..eq_idx].trim().to_ascii_lowercase();
        let (value, after) = parse_bib_value(rest[eq_idx + 1..].trim_start(), strings);
        if !name.is_empty() {
            fields.insert(name, value);
        }
        rest = after;
    }

    fields
}

fn parse_bib_value<'a>(input: &'a str, strings: &BTreeMap<String, String>) -> (String, &'a str) {
    let mut result = String::new();
    let mut rest = input;

    loop {
        rest = rest.trim_start();
        let (piece, after) = if rest.starts_with('{') {
            match take_braced(rest) {
                Some((inner, rem)) => (inner.to_owned(), rem),
                None => (rest.to_owned(), ""),
            }
        } else if let Some(after_quote) = rest.strip_prefix('"') {
            take_quoted(after_quote)
        } else {
            let end = rest
                .find([',', '#', ' ', '\t', '\r', '\n'])
                .unwrap_or(rest.len());
            let token = rest[..end].trim();
            let resolved = strings
                .get(&token.to_ascii_lowercase())
                .cloned()
                .unwrap_or_else(|| token.to_owned());
            (resolved, &rest[end..])
        };

        result.push_str(&piece);
        let after_ws = after.trim_start();
        if let Some(more) = after_ws.strip_prefix('#') {
            rest = more;
        } else {
            return (result, after_ws);
        }
    }
}

fn take_quoted(after_open_quote: &str) -> (String, &str) {
    let mut depth: usize = 0;
    let mut escaped = false;
    for (idx, ch) in after_open_quote.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '"' if depth == 0 => {
                return (
                    after_open_quote[..idx].to_owned(),
                    &after_open_quote[idx + 1..],
                );
            }
            _ => {}
        }
    }
    (after_open_quote.to_owned(), "")
}

/// Runs native `bib2gls` for all `\glsxtr@resource` directives found in `root_aux`.
pub fn run_bib2gls<E: std::fmt::Display>(
    root_aux: &str,
    mut contents: impl FnMut(&str) -> Result<Option<Vec<u8>>, E>,
) -> Result<Bib2GlsOutput, Bib2GlsError> {
    let aux = parse_aux(root_aux, &mut contents)?;
    let mut output = Bib2GlsOutput::default();

    // First-use order for `sort={use}`.
    let mut use_order: BTreeMap<String, usize> = BTreeMap::new();
    let mut recorded_labels: BTreeSet<String> = BTreeSet::new();
    let mut locations_by_label: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    for rec in &aux.records {
        let next_idx = use_order.len();
        use_order.entry(rec.label.clone()).or_insert(next_idx);
        recorded_labels.insert(rec.label.clone());
        if !rec.location.is_empty() {
            locations_by_label
                .entry(rec.label.clone())
                .or_default()
                .push((rec.location.clone(), rec.format.clone()));
        }
    }
    for (label, _) in &aux.see_records {
        recorded_labels.insert(label.clone());
    }

    for resource in &aux.resources {
        let mut all_entries: Vec<BibEntry> = Vec::new();
        for src in &resource.sources {
            let bytes = contents(src)
                .map_err(|err| Bib2GlsError::Io {
                    path: src.clone(),
                    message: err.to_string(),
                })?
                .ok_or_else(|| Bib2GlsError::MissingBib { path: src.clone() })?;
            let text = String::from_utf8_lossy(&bytes);
            all_entries.extend(parse_bib(src, &text)?);
        }

        let by_key: BTreeMap<String, &BibEntry> =
            all_entries.iter().map(|e| (e.key.clone(), e)).collect();

        // Determine selected labels.
        let selected_keys: BTreeSet<String> = match resource.selection {
            SelectionMode::All => all_entries.iter().map(|e| e.key.clone()).collect(),
            SelectionMode::RecordedOnly => recorded_labels
                .iter()
                .filter(|k| by_key.contains_key(*k))
                .cloned()
                .collect(),
            SelectionMode::RecordedAndDeps => {
                let mut set = BTreeSet::new();
                let mut queue: Vec<String> = recorded_labels
                    .iter()
                    .filter(|k| by_key.contains_key(*k))
                    .cloned()
                    .collect();
                while let Some(key) = queue.pop() {
                    if !set.insert(key.clone()) {
                        continue;
                    }
                    if let Some(entry) = by_key.get(&key) {
                        for dep in entry.dependencies() {
                            if by_key.contains_key(&dep) && !set.contains(&dep) {
                                queue.push(dep);
                            }
                        }
                    }
                }
                set
            }
        };

        let mut selected: Vec<&BibEntry> = all_entries
            .iter()
            .filter(|e| selected_keys.contains(&e.key))
            .collect();

        // Apply sorting.
        match resource.sort {
            SortMode::None => {}
            SortMode::Use => {
                selected.sort_by_key(|e| {
                    (use_order.get(&e.key).copied().unwrap_or(usize::MAX), &e.key)
                });
            }
            SortMode::Locale(locale) => {
                selected.sort_by(|a, b| {
                    compare_locale(a.sort_key(), b.sort_key(), locale)
                        .then_with(|| a.key.cmp(&b.key))
                });
            }
        }

        let glstex = render_glstex(
            &selected,
            resource,
            &locations_by_label,
            &mut output.warnings,
        );
        output.files.insert(resource.output.clone(), glstex);
    }

    Ok(output)
}

fn render_glstex(
    entries: &[&BibEntry],
    resource: &ResourceSpec,
    locations_by_label: &BTreeMap<String, Vec<(String, String)>>,
    warnings: &mut Vec<String>,
) -> String {
    let mut out = String::from(
        "% Encoding: UTF-8\n\
         % Generated by hotlatex bib2gls (native Rust engine)\n\n",
    );

    let prefix = resource.prefix.as_deref().unwrap_or("");
    for entry in entries {
        let label = format!("{prefix}{}", entry.key);
        let opts = format_entry_options(entry, resource);
        match entry.entry_type.as_str() {
            "abbreviation" | "acronym" => {
                let short = entry.fields.get("short").map(String::as_str).unwrap_or("");
                let long = entry.fields.get("long").map(String::as_str).unwrap_or("");
                if opts.is_empty() {
                    out.push_str(&format!(
                        "\\newabbreviation{{{label}}}{{{short}}}{{{long}}}\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "\\newabbreviation[{opts}]{{{label}}}{{{short}}}{{{long}}}\n"
                    ));
                }
            }
            "symbol" => {
                let symbol = entry
                    .fields
                    .get("symbol")
                    .or_else(|| entry.fields.get("name"))
                    .map(String::as_str)
                    .unwrap_or("");
                if opts.is_empty() {
                    out.push_str(&format!("\\glsxtrnewsymbol{{{label}}}{{{symbol}}}\n"));
                } else {
                    out.push_str(&format!(
                        "\\glsxtrnewsymbol[{opts}]{{{label}}}{{{symbol}}}\n"
                    ));
                }
            }
            "number" => {
                let name = entry.fields.get("name").map(String::as_str).unwrap_or("");
                if opts.is_empty() {
                    out.push_str(&format!("\\glsxtrnewnumber{{{label}}}{{{name}}}\n"));
                } else {
                    out.push_str(&format!("\\glsxtrnewnumber[{opts}]{{{label}}}{{{name}}}\n"));
                }
            }
            "index" | "indexplural" => {
                let mut idx_opts = opts;
                if !entry.fields.contains_key("description") {
                    if !idx_opts.is_empty() {
                        idx_opts.push(',');
                    }
                    idx_opts.push_str("description={\\nopostdesc}");
                }
                out.push_str(&format!("\\newglossaryentry{{{label}}}{{{idx_opts}}}\n"));
            }
            "entry" | "dualentry" | "bibtexentry" => {
                let desc = entry
                    .fields
                    .get("description")
                    .map(String::as_str)
                    .unwrap_or("");
                if desc.is_empty() {
                    out.push_str(&format!("\\newglossaryentry{{{label}}}{{{opts}}}\n"));
                } else {
                    out.push_str(&format!(
                        "\\longnewglossaryentry{{{label}}}{{{opts}}}{{{desc}}}\n"
                    ));
                }
            }
            other => {
                warnings.push(format!(
                    "bib2gls: treating unknown entry type `@{other}` for `{label}` as `@entry`"
                ));
                let desc = entry
                    .fields
                    .get("description")
                    .map(String::as_str)
                    .unwrap_or("");
                out.push_str(&format!(
                    "\\longnewglossaryentry{{{label}}}{{{opts}}}{{{desc}}}\n"
                ));
            }
        }

        if resource.save_locations
            && let Some(locs) = locations_by_label.get(&entry.key)
            && !locs.is_empty()
        {
            let mut sorted = locs.clone();
            sorted.sort_by(|a, b| {
                LocationKind::parse(&a.0)
                    .cmp(&LocationKind::parse(&b.0))
                    .then_with(|| a.1.cmp(&b.1))
            });
            sorted.dedup();
            let loclist = format_location_list(&sorted, "--", ", ", 3);
            out.push_str(&format!(
                "\\bibgls@setentryfield{{{label}}}{{loclist}}{{{loclist}}}\n"
            ));
        }
    }

    out
}

fn format_entry_options(entry: &BibEntry, resource: &ResourceSpec) -> String {
    let mut parts = Vec::new();
    let skip_fields: &[&str] = match entry.entry_type.as_str() {
        "abbreviation" | "acronym" => &["short", "long"],
        "symbol" => &["symbol"],
        "number" => &["name"],
        "entry" | "dualentry" | "bibtexentry" => &["description"],
        _ => &["description"],
    };

    if let Some(ref gtype) = resource.glossary_type
        && !entry.fields.contains_key("type")
    {
        parts.push(format!("type={{{gtype}}}"));
    }

    for (field, val) in &entry.fields {
        if skip_fields.contains(&field.as_str()) {
            continue;
        }
        parts.push(format!("{field}={{{val}}}"));
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    #[test]
    fn parses_aux_resources_and_records() {
        let aux = "\
\\relax
\\@input{ch1.aux}
\\glsxtr@resource{src={entries,abbrevs},sort={en-US},selection={all}}{main}
\\glsxtr@record{alpha}{}{page}{glsnumberformat}{1}
\\glsxtr@record{alpha}{}{page}{glsnumberformat}{2}
\\glsxtr@recordsee{beta}{alpha}
";
        let ch1 = "\\glsxtr@record{gamma}{}{page}{glsnumberformat}{5}\n";
        let data = parse_aux("main.aux", |path| {
            let content = match path {
                "main.aux" => Some(aux.as_bytes().to_vec()),
                "ch1.aux" => Some(ch1.as_bytes().to_vec()),
                _ => None,
            };
            Ok::<_, Infallible>(content)
        })
        .unwrap();

        assert_eq!(data.resources.len(), 1);
        assert_eq!(data.resources[0].sources, ["entries.bib", "abbrevs.bib"]);
        assert_eq!(data.resources[0].output, "main.glstex");
        assert_eq!(data.resources[0].selection, SelectionMode::All);
        assert_eq!(data.records.len(), 3);
        assert_eq!(data.see_records, [("beta".to_owned(), "alpha".to_owned())]);
    }

    #[test]
    fn parses_bib_with_macros_concat_and_nested_braces() {
        let bib = r#"
@comment{ignored}
@string{org = "ISO"}

@entry{pdf,
  name = {PDF},
  description = org # " {32000-2} document format",
}

@abbreviation{hlx,
  short = {HLX},
  long = {HotLaTeX},
  parent = {pdf},
}

@symbol{pi,
  symbol = {$\pi$},
  sort = {pi},
  description = {Circle constant},
}

@number{dozen,
  name = {12},
  description = {Twelve items},
}

@index{indexing,
  name = {indexing},
}
"#;
        let entries = parse_bib("test.bib", bib).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(
            entries[0].fields.get("description").map(String::as_str),
            Some("ISO {32000-2} document format")
        );
        assert_eq!(entries[1].dependencies(), ["pdf"]);
        assert_eq!(entries[2].entry_type, "symbol");
        assert_eq!(entries[3].entry_type, "number");
        assert_eq!(entries[4].entry_type, "index");
    }

    #[test]
    fn runs_bib2gls_with_dependency_closure_and_sorting() {
        let aux = "\
\\glsxtr@resource{src={terms},sort={en},selection={recorded and deps}}{out}
\\glsxtr@record{child}{}{page}{glsnumberformat}{1}
\\glsxtr@record{child}{}{page}{glsnumberformat}{2}
\\glsxtr@record{child}{}{page}{glsnumberformat}{3}
";
        let bib = r#"
@entry{unused,
  name = {Unused},
  description = {Should be excluded},
}
@entry{parent_term,
  name = {Alpha Parent},
  description = {Included as dependency},
}
@entry{child,
  name = {Zeta Child},
  parent = {parent_term},
  description = {Recorded term},
}
@abbreviation{api,
  short = {API},
  long = {Application Programming Interface},
}
"#;
        let res = run_bib2gls("main.aux", |path| {
            let content = match path {
                "main.aux" => Some(aux.as_bytes().to_vec()),
                "terms.bib" => Some(bib.as_bytes().to_vec()),
                _ => None,
            };
            Ok::<_, Infallible>(content)
        })
        .unwrap();

        let glstex = &res.files["out.glstex"];
        assert!(!glstex.contains("unused"));
        assert!(glstex.contains("\\longnewglossaryentry{parent_term}"));
        assert!(glstex.contains("\\longnewglossaryentry{child}"));
        // Alpha Parent sorts before Zeta Child.
        assert!(glstex.find("parent_term").unwrap() < glstex.find("child").unwrap());
        // Consecutive pages 1, 2, 3 collapse to 1--3.
        assert!(glstex.contains("\\bibgls@setentryfield{child}{loclist}{\\glsnumberformat{1--3}}"));
    }

    #[test]
    fn reports_missing_bib_source() {
        let aux = "\\glsxtr@resource{src={missing}}{out}\n";
        let err = run_bib2gls("main.aux", |path| {
            let content = (path == "main.aux").then(|| aux.as_bytes().to_vec());
            Ok::<_, Infallible>(content)
        })
        .unwrap_err();
        assert_eq!(
            err,
            Bib2GlsError::MissingBib {
                path: "missing.bib".to_owned()
            }
        );
    }
}
