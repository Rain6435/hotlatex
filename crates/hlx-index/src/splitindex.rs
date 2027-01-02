//! Native Rust implementation of `splitindex`.
//!
//! Packages such as `splitidx` (without the `split` option) and `imakeidx` (with `splitindex`)
//! write entries for several indexes into a single `.idx` file using `\indexentry[name]{key}{page}`.
//! This module splits those entries by index name and formats deterministic per-index `.ind` output.

use std::collections::BTreeMap;

use thiserror::Error;

use crate::collate::{
    CollationLocale, LocationKind, fold_for_sort, format_location_list, letter_group_heading,
    split_key_encap, split_sort_actual, split_unescaped, take_braced, wrap_encap,
};

/// Errors produced while splitting or formatting a combined `.idx` file.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SplitIndexError {
    /// An `\indexentry[...` directive was missing its closing `]`.
    #[error("line {line}: unclosed index name bracket in \\indexentry")]
    UnclosedBracket { line: usize },
    /// An `\indexentry` directive was missing its `{key}` or `{page}` argument.
    #[error("line {line}: malformed \\indexentry arguments")]
    MalformedEntry { line: usize },
}

/// Configuration for [`split_idx`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitIndexOptions {
    /// Target index name used for plain `\indexentry{...}{...}` lines without `[name]`.
    pub default_index: String,
    /// Separator inserted between `job_name` and the index name (TeX Live default: `"-"`).
    pub separator: String,
    /// Collation locale used when sorting each split index.
    pub locale: CollationLocale,
}

impl Default for SplitIndexOptions {
    fn default() -> Self {
        Self {
            default_index: "idx".to_owned(),
            separator: "-".to_owned(),
            locale: CollationLocale::General,
        }
    }
}

/// Generated outputs for a single split index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitIndexOutput {
    /// Target index identifier (e.g., `"idx"`, `"nam"`, `"aut"`).
    pub index_name: String,
    /// Conventional split `.idx` filename (`{job_name}-{index_name}.idx`).
    pub idx_path: String,
    /// Conventional output `.ind` filename (`{job_name}-{index_name}.ind`).
    pub ind_path: String,
    /// Normalized `.idx` content containing plain `\indexentry{...}{...}` lines.
    pub idx_content: String,
    /// Formatted LaTeX `theindex` environment (`.ind` content).
    pub ind_content: String,
    /// Number of `\indexentry` lines assigned to this index.
    pub entry_count: usize,
}

/// Splits a combined `.idx` file by `\indexentry[name]` and formats per-index `.ind` outputs.
///
/// The returned map is ordered deterministically by index name.
pub fn split_idx(
    job_name: &str,
    raw_idx: &str,
    options: &SplitIndexOptions,
) -> Result<BTreeMap<String, SplitIndexOutput>, SplitIndexError> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (zero_idx, raw_line) in raw_idx.lines().enumerate() {
        let line_no = zero_idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('%') {
            continue;
        }
        let Some(after_cmd) = line.strip_prefix("\\indexentry") else {
            continue;
        };
        let after_ws = after_cmd.trim_start();
        let (target_name, rest) = if let Some(after_bracket) = after_ws.strip_prefix('[') {
            let Some((name, remaining)) = after_bracket.split_once(']') else {
                return Err(SplitIndexError::UnclosedBracket { line: line_no });
            };
            let name = name.trim();
            let chosen = if name.is_empty() {
                options.default_index.clone()
            } else {
                name.to_owned()
            };
            (chosen, remaining)
        } else {
            (options.default_index.clone(), after_ws)
        };

        let Some((key, after_key)) = take_braced(rest) else {
            return Err(SplitIndexError::MalformedEntry { line: line_no });
        };
        let Some((page, _)) = take_braced(after_key) else {
            return Err(SplitIndexError::MalformedEntry { line: line_no });
        };
        grouped
            .entry(target_name)
            .or_default()
            .push(format!("\\indexentry{{{key}}}{{{page}}}"));
    }

    let mut outputs = BTreeMap::new();
    for (name, lines) in grouped {
        let entry_count = lines.len();
        let idx_content = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
        let (ind_content, _) = format_theindex(&idx_content, options.locale)?;
        let stem = format!("{job_name}{}{name}", options.separator);
        outputs.insert(
            name.clone(),
            SplitIndexOutput {
                index_name: name,
                idx_path: format!("{stem}.idx"),
                ind_path: format!("{stem}.ind"),
                idx_content,
                ind_content,
                entry_count,
            },
        );
    }
    Ok(outputs)
}

/// Internal parsed index entry ready for grouping and rendering.
#[derive(Debug, Clone)]
struct IndexItem {
    /// Up to 3 levels of `(sort_key, display_text)`.
    levels: Vec<(String, String)>,
    encap: String,
    range_kind: RangeMarker,
    page: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeMarker {
    None,
    Open,
    Close,
}

/// Parses plain `\indexentry{key}{page}` lines and renders a deterministic `\begin{theindex}` block.
pub fn format_theindex(
    raw_entries: &str,
    locale: CollationLocale,
) -> Result<(String, usize), SplitIndexError> {
    let mut items = Vec::new();
    for (zero_idx, raw_line) in raw_entries.lines().enumerate() {
        let line_no = zero_idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('%') {
            continue;
        }
        let Some(after_cmd) = line.strip_prefix("\\indexentry") else {
            continue;
        };
        let Some((raw_key, after_key)) = take_braced(after_cmd) else {
            return Err(SplitIndexError::MalformedEntry { line: line_no });
        };
        let Some((page, _)) = take_braced(after_key) else {
            return Err(SplitIndexError::MalformedEntry { line: line_no });
        };
        let (key, raw_encap) = split_key_encap(raw_key);
        let (range_kind, encap) = if let Some(rest) = raw_encap.strip_prefix('(') {
            (RangeMarker::Open, rest.to_owned())
        } else if let Some(rest) = raw_encap.strip_prefix(')') {
            (RangeMarker::Close, rest.to_owned())
        } else {
            (RangeMarker::None, raw_encap)
        };
        let levels = split_unescaped(&key, '!')
            .into_iter()
            .take(3)
            .map(|part| split_sort_actual(&part))
            .collect::<Vec<_>>();
        if levels.is_empty() {
            continue;
        }
        items.push(IndexItem {
            levels,
            encap,
            range_kind,
            page: page.trim().to_owned(),
        });
    }

    let total_entries = items.len();
    let rendered = render_tree(&items, locale);
    Ok((rendered, total_entries))
}

#[derive(Debug, Default)]
struct TreeNode {
    display: String,
    locations: Vec<(String, String, RangeMarker)>,
    children: BTreeMap<NodeKey, TreeNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeKey {
    folded: String,
    lower: String,
    exact: String,
}

impl NodeKey {
    fn new(sort_key: &str, locale: CollationLocale) -> Self {
        Self {
            folded: fold_for_sort(sort_key, locale),
            lower: sort_key.to_lowercase(),
            exact: sort_key.to_owned(),
        }
    }
}

impl Ord for NodeKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.folded
            .cmp(&other.folded)
            .then_with(|| self.lower.cmp(&other.lower))
            .then_with(|| self.exact.cmp(&other.exact))
    }
}

impl PartialOrd for NodeKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn render_tree(items: &[IndexItem], locale: CollationLocale) -> String {
    let mut root: BTreeMap<NodeKey, TreeNode> = BTreeMap::new();
    for item in items {
        let mut cur_map = &mut root;
        for (depth, (sort_key, display)) in item.levels.iter().enumerate() {
            let key = NodeKey::new(sort_key, locale);
            let node = cur_map.entry(key).or_insert_with(|| TreeNode {
                display: display.clone(),
                locations: Vec::new(),
                children: BTreeMap::new(),
            });
            if depth + 1 == item.levels.len() {
                node.locations
                    .push((item.page.clone(), item.encap.clone(), item.range_kind));
            }
            cur_map = &mut node.children;
        }
    }

    let mut out = String::from("\\begin{theindex}\n\n");
    let mut prev_group: Option<String> = None;
    for (key, node) in &root {
        let group = letter_group_heading(&key.exact, locale);
        if let Some(ref prev) = prev_group
            && *prev != group
        {
            out.push_str("\n  \\indexspace\n\n");
        }
        prev_group = Some(group);
        emit_node(node, 0, &mut out);
    }
    out.push_str("\n\\end{theindex}\n");
    out
}

fn emit_node(node: &TreeNode, depth: usize, out: &mut String) {
    let cmd = match depth {
        0 => "  \\item ",
        1 => "    \\subitem ",
        _ => "      \\subsubitem ",
    };
    out.push_str(cmd);
    out.push_str(&node.display);
    if !node.locations.is_empty() {
        let formatted = format_node_locations(&node.locations);
        if !formatted.is_empty() {
            out.push_str(", ");
            out.push_str(&formatted);
        }
    }
    out.push('\n');
    for child in node.children.values() {
        emit_node(child, depth + 1, out);
    }
}

fn format_node_locations(raw: &[(String, String, RangeMarker)]) -> String {
    let mut sorted = raw.to_vec();
    sorted.sort_by(|a, b| {
        LocationKind::parse(&a.0)
            .cmp(&LocationKind::parse(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });

    // Resolve explicit `(` / `)` ranges first, then collapse consecutive pages.
    let mut pieces = Vec::new();
    let mut normals: Vec<(String, String)> = Vec::new();
    let mut open_stack: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (page, encap, marker) in sorted {
        match marker {
            RangeMarker::Open => {
                open_stack.entry(encap).or_default().push(page);
            }
            RangeMarker::Close => {
                if let Some(starts) = open_stack.get_mut(&encap)
                    && let Some(start) = starts.pop()
                {
                    let range = if start == page {
                        start
                    } else {
                        format!("{start}--{page}")
                    };
                    pieces.push((LocationKind::parse(&page), wrap_encap(&range, &encap)));
                } else {
                    normals.push((page, encap));
                }
            }
            RangeMarker::None => {
                normals.push((page, encap));
            }
        }
    }

    // Flush any unmatched range openers as plain locations.
    for (encap, starts) in open_stack {
        for start in starts {
            normals.push((start, encap.clone()));
        }
    }

    normals.sort_by(|a, b| {
        LocationKind::parse(&a.0)
            .cmp(&LocationKind::parse(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    normals.dedup();

    let normal_str = format_location_list(&normals, "--", ", ", 3);
    if pieces.is_empty() {
        return normal_str;
    }

    pieces.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut all = Vec::new();
    if !normal_str.is_empty() {
        all.push(normal_str);
    }
    for (_, p) in pieces {
        all.push(p);
    }
    all.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_indexes_and_default_index() {
        let input = "\
\\indexentry[nam]{Knuth, Donald}{1}
\\indexentry[nam]{Lamport, Leslie}{3}
\\indexentry[sub]{Typesetting}{2}
\\indexentry{Default term}{5}
\\indexentry[nam]{Knuth, Donald}{2}
";
        let outputs = split_idx("main", input, &SplitIndexOptions::default()).unwrap();
        let keys: Vec<&str> = outputs.keys().map(String::as_str).collect();
        assert_eq!(keys, ["idx", "nam", "sub"]);

        assert_eq!(outputs["idx"].idx_path, "main-idx.idx");
        assert_eq!(outputs["idx"].ind_path, "main-idx.ind");
        assert_eq!(outputs["idx"].entry_count, 1);
        assert!(
            outputs["idx"]
                .ind_content
                .contains("\\item Default term, 5")
        );

        assert_eq!(outputs["nam"].entry_count, 3);
        assert!(
            outputs["nam"]
                .ind_content
                .contains("\\item Knuth, Donald, 1, 2")
        );
        assert!(
            outputs["nam"]
                .ind_content
                .contains("\\item Lamport, Leslie, 3")
        );
        assert!(outputs["nam"].ind_content.contains("\\indexspace"));
    }

    #[test]
    fn handles_subentries_sort_keys_encaps_and_ranges() {
        let input = "\
\\indexentry[idx]{alpha@\\textit{alpha}!first|(textbf}{2}
\\indexentry[idx]{alpha@\\textit{alpha}!first|)textbf}{5}
\\indexentry[idx]{beta}{1}
\\indexentry[idx]{beta}{2}
\\indexentry[idx]{beta}{3}
\\indexentry[idx]{beta}{4}
";
        let outputs = split_idx("doc", input, &SplitIndexOptions::default()).unwrap();
        let ind = &outputs["idx"].ind_content;
        assert!(ind.contains("\\item \\textit{alpha}"));
        assert!(ind.contains("\\subitem first, \\textbf{2--5}"));
        assert!(ind.contains("\\item beta, 1--4"));
    }

    #[test]
    fn rejects_malformed_splitindex_entries() {
        let err = split_idx(
            "main",
            "\\indexentry[unclosed{foo}{1}\n",
            &SplitIndexOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err, SplitIndexError::UnclosedBracket { line: 1 });

        let err = split_idx(
            "main",
            "\\indexentry[nam]{missing_page\n",
            &SplitIndexOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err, SplitIndexError::MalformedEntry { line: 1 });
    }
}
