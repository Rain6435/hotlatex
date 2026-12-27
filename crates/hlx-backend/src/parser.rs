use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use hlx_span::{ByteRange, LineIndex, SourceLocation, SpanId, SpanNodeInput, SpanTable};
use hlx_vfs::{ContentHash, EditSummary, FileId, FileRevision};

use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity};
use crate::error::BackendError;

#[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
type ParsedTree = tree_sitter::Tree;
#[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
type ParsedTree = crate::parser_pure::PureSyntaxTree;

/// Wrapper around either the native `tree-sitter-latex` parser or the zero-dependency
/// pure-Rust LaTeX parser.
pub(crate) struct LatexParser {
    #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
    inner: tree_sitter::Parser,
}

impl std::fmt::Debug for LatexParser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
        let kind = "tree-sitter";
        #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
        let kind = "pure-rust";
        f.debug_struct("LatexParser").field("kind", &kind).finish()
    }
}

/// Creates and configures the active LaTeX parser for this build configuration.
pub(crate) fn create_latex_parser() -> Result<LatexParser, BackendError> {
    #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
    {
        let mut inner = tree_sitter::Parser::new();
        let language = tree_sitter_latex::LANGUAGE;
        inner.set_language(&language.into()).map_err(|err| {
            BackendError::ParserInit(format!("failed to load latex grammar: {err}"))
        })?;
        Ok(LatexParser { inner })
    }
    #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
    {
        Ok(LatexParser {})
    }
}

/// Logical top-level block category extracted from the LaTeX CST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawBlockKind {
    /// Preamble directive (`\documentclass`, `\usepackage`, `\title`, `\newcommand`, etc.).
    Preamble,
    /// Sectioning header (`\section`, `\subsection`, `\subsubsection`, `\chapter`, `\part`).
    Heading,
    /// Body paragraph or inline run.
    Paragraph,
    /// Standalone display math (`$$...$$`, `\[...\]`, `equation`, `align`, etc.).
    DisplayMath,
    /// Environment block (`itemize`, `enumerate`, `quote`, `tabular`, `figure`, `verbatim`).
    Environment,
    /// Standalone structural command (`\maketitle`, `\tableofcontents`, `\input`, `\include`, `\newpage`).
    Command,
}

/// Extracted block node paired with its stable `SpanId` and line-level child `SpanId`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawBlock {
    pub(crate) kind: RawBlockKind,
    pub(crate) in_document_body: bool,
    pub(crate) range: ByteRange,
    pub(crate) content_hash: [u8; 32],
    pub(crate) span_id: SpanId,
    /// Line-level sub-ranges paired with their allocated child `SpanId`s.
    pub(crate) line_spans: Vec<(ByteRange, SpanId)>,
}

impl RawBlock {
    /// Returns the deepest line-level `SpanId` enclosing `byte_offset`, falling back to `self.span_id`.
    pub(crate) fn span_for_offset(&self, byte_offset: usize) -> SpanId {
        for &(range, sid) in &self.line_spans {
            if range.start <= byte_offset && byte_offset <= range.end {
                return sid;
            }
        }
        // Binary search fallback: nearest preceding line span.
        if let Some((_, sid)) = self
            .line_spans
            .iter()
            .rev()
            .find(|(range, _)| range.start <= byte_offset)
        {
            return *sid;
        }
        self.span_id
    }
}

/// Incrementally maintained parse state for a single source file.
#[derive(Debug)]
pub(crate) struct ParsedFile {
    pub(crate) file_id: FileId,
    pub(crate) revision: FileRevision,
    pub(crate) content_hash: ContentHash,
    pub(crate) text: Arc<str>,
    pub(crate) tree: ParsedTree,
    pub(crate) line_index: LineIndex,
    pub(crate) span_table: SpanTable,
    pub(crate) blocks: Vec<RawBlock>,
    pub(crate) syntax_diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExtractedBlock {
    pub(crate) kind: RawBlockKind,
    pub(crate) in_document_body: bool,
    pub(crate) range: ByteRange,
    pub(crate) content_hash: [u8; 32],
}

impl ParsedFile {
    /// Performs an initial full parse and constructs the initial [`SpanTable`].
    pub(crate) fn parse_initial(
        parser: &mut LatexParser,
        file_id: FileId,
        revision: FileRevision,
        content_hash: ContentHash,
        text: Arc<str>,
    ) -> Result<Self, BackendError> {
        #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
        let (tree, extracted) = {
            let masked = crate::macros::mask_split_definitions(text.as_ref());
            let source = masked.as_deref().unwrap_or(text.as_ref());
            let tree = parser.inner.parse(source, None).ok_or_else(|| {
                BackendError::ParserInit("tree-sitter returned no syntax tree".into())
            })?;
            let extracted = ts::extract_blocks(text.as_ref(), tree.root_node());
            (tree, extracted)
        };

        #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
        let (tree, extracted) = {
            let _ = parser;
            let masked = crate::macros::mask_split_definitions(text.as_ref());
            let tree = crate::parser_pure::PureSyntaxTree::parse_document(
                masked.as_deref().unwrap_or(text.as_ref()),
            );
            let extracted = tree.extract_blocks(text.as_ref());
            (tree, extracted)
        };

        let line_index = LineIndex::new(text.as_ref());
        let line_ranges_list: Vec<Vec<ByteRange>> = extracted
            .iter()
            .map(|ext| compute_line_ranges_for_block(text.as_ref(), ext.range))
            .collect();
        let inputs: Vec<SpanNodeInput> = extracted
            .iter()
            .zip(line_ranges_list.iter())
            .map(|(ext, lr)| to_span_node_input(ext, lr))
            .collect();
        let span_table = SpanTable::from_tree(file_id, &inputs)?;
        let blocks = assign_spans_from_entries(&extracted, &line_ranges_list, span_table.entries());

        let mut parsed = Self {
            file_id,
            revision,
            content_hash,
            text,
            tree,
            line_index,
            span_table,
            blocks,
            syntax_diagnostics: Vec::new(),
        };
        #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
        {
            parsed.syntax_diagnostics = ts::collect_syntax_diagnostics(&parsed);
        }
        #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
        {
            parsed.syntax_diagnostics = parsed.tree.collect_diagnostics(&parsed);
        }
        Ok(parsed)
    }

    /// Incrementally re-parses this file and updates only the affected window of [`SpanTable`].
    pub(crate) fn update_incremental(
        &mut self,
        parser: &mut LatexParser,
        revision: FileRevision,
        content_hash: ContentHash,
        new_text: Arc<str>,
        edit_hint: Option<&EditSummary>,
    ) -> Result<(), BackendError> {
        if self.content_hash == content_hash {
            self.revision = revision;
            return Ok(());
        }

        let (old_range, new_end_byte, replacement_str) =
            compute_edit_span(self.text.as_ref(), new_text.as_ref(), edit_hint);
        let byte_delta = (new_text.len() as isize) - (self.text.len() as isize);

        #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
        let (new_tree, extracted) = {
            let start_position = ts::byte_to_ts_point(&self.line_index, old_range.start);
            let old_end_position = ts::byte_to_ts_point(&self.line_index, old_range.end);

            // Patch line index incrementally.
            let line_patch_ok = self
                .line_index
                .apply_edit(old_range.clone(), replacement_str)
                .is_ok();
            if !line_patch_ok {
                self.line_index = LineIndex::new(new_text.as_ref());
            }
            let new_end_position = ts::byte_to_ts_point(&self.line_index, new_end_byte);

            // Notify tree-sitter of the exact byte/row/col delta before re-parsing.
            self.tree.edit(&tree_sitter::InputEdit {
                start_byte: old_range.start,
                old_end_byte: old_range.end,
                new_end_byte,
                start_position,
                old_end_position,
                new_end_position,
            });

            // An edit can change the mask outside its own range, so a masked file is parsed anew.
            let masked = crate::macros::mask_split_definitions(new_text.as_ref());
            let was_masked = crate::macros::mask_split_definitions(self.text.as_ref()).is_some();
            let old_tree = (masked.is_none() && !was_masked).then_some(&self.tree);
            let new_tree = parser
                .inner
                .parse(masked.as_deref().unwrap_or(new_text.as_ref()), old_tree)
                .ok_or_else(|| {
                    BackendError::ParserInit("incremental tree-sitter parse failed".into())
                })?;
            let extracted = ts::extract_blocks(new_text.as_ref(), new_tree.root_node());
            (new_tree, extracted)
        };

        #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
        let (new_tree, extracted) = {
            let _ = (parser, new_end_byte);
            // Patch line index incrementally.
            let line_patch_ok = self
                .line_index
                .apply_edit(old_range.clone(), replacement_str)
                .is_ok();
            if !line_patch_ok {
                self.line_index = LineIndex::new(new_text.as_ref());
            }
            // An edit can change the mask outside its own range, so a masked file is parsed anew.
            let masked = crate::macros::mask_split_definitions(new_text.as_ref());
            let was_masked = crate::macros::mask_split_definitions(self.text.as_ref()).is_some();
            let new_tree = if masked.is_none() && !was_masked {
                self.tree.update_incremental(
                    self.text.as_ref(),
                    new_text.as_ref(),
                    &old_range,
                    byte_delta,
                    replacement_str,
                )
            } else {
                crate::parser_pure::PureSyntaxTree::parse_document(
                    masked.as_deref().unwrap_or(new_text.as_ref()),
                )
            };
            let extracted = new_tree.extract_blocks(new_text.as_ref());
            (new_tree, extracted)
        };

        self.sync_span_table(new_text.as_ref(), &extracted, old_range, byte_delta)?;

        self.revision = revision;
        self.content_hash = content_hash;
        self.text = new_text;
        self.tree = new_tree;
        #[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
        {
            self.syntax_diagnostics = ts::collect_syntax_diagnostics(self);
        }
        #[cfg(not(all(feature = "tree-sitter-parser", not(target_arch = "wasm32"))))]
        {
            self.syntax_diagnostics = self.tree.collect_diagnostics(self);
        }
        Ok(())
    }

    fn sync_span_table(
        &mut self,
        new_text: &str,
        extracted: &[ExtractedBlock],
        edit_range: Range<usize>,
        byte_delta: isize,
    ) -> Result<(), BackendError> {
        let old_len = self.blocks.len();
        let new_len = extracted.len();

        // Longest unchanged prefix (same exact byte range, kind, body flag, and hash).
        let mut prefix = 0usize;
        while prefix < old_len && prefix < new_len {
            let old = &self.blocks[prefix];
            let new = &extracted[prefix];
            if old.kind == new.kind
                && old.in_document_body == new.in_document_body
                && old.range == new.range
                && old.content_hash == new.content_hash
            {
                prefix += 1;
            } else {
                break;
            }
        }

        // Longest unchanged suffix (shifted by byte_delta, same hash & metadata).
        let mut suffix = 0usize;
        while suffix < (old_len - prefix) && suffix < (new_len - prefix) {
            let old = &self.blocks[old_len - 1 - suffix];
            let new = &extracted[new_len - 1 - suffix];
            let shifted_start = shift_usize(old.range.start, byte_delta);
            let shifted_end = shift_usize(old.range.end, byte_delta);
            if old.kind == new.kind
                && old.in_document_body == new.in_document_body
                && shifted_start == Some(new.range.start)
                && shifted_end == Some(new.range.end)
                && old.content_hash == new.content_hash
            {
                suffix += 1;
            } else {
                break;
            }
        }

        // Fast path: identical block sequence and byte ranges.
        if prefix == old_len && new_len == old_len {
            return Ok(());
        }

        let old_mid_end = old_len - suffix;
        let new_mid_end = new_len - suffix;
        let old_mid_count = old_mid_end - prefix;
        let new_mid_count = new_mid_end - prefix;

        let mut remap_map: BTreeMap<SpanId, SpanId> = BTreeMap::new();
        let mut new_mid_blocks: Vec<RawBlock> = Vec::with_capacity(new_mid_count);

        if old_mid_count == 1 && new_mid_count == 1 {
            // Most common live-typing edit: single paragraph/heading modified in place.
            let target_id = self.blocks[prefix].span_id;
            let lr = compute_line_ranges_for_block(new_text, extracted[prefix].range);
            let replacement = to_span_node_input(&extracted[prefix], &lr);
            let res =
                self.span_table
                    .replace_subtree(target_id, replacement, edit_range, byte_delta)?;
            record_remaps(&mut remap_map, &res.remapped);
            new_mid_blocks.push(build_raw_block_from_ids(
                &extracted[prefix],
                &lr,
                &res.allocated,
            ));
        } else if old_mid_count == 0 && new_mid_count > 0 {
            // Pure insertion between unchanged neighbors.
            let left = prefix.checked_sub(1).and_then(|i| {
                self.blocks[i]
                    .line_spans
                    .last()
                    .map(|&(_, sid)| sid)
                    .or(Some(self.blocks[i].span_id))
            });
            let right = if old_mid_end < old_len {
                Some(self.blocks[old_mid_end].span_id)
            } else {
                None
            };
            if byte_delta != 0 {
                let shift_from = self
                    .blocks
                    .get(old_mid_end)
                    .map_or(edit_range.start, |b| b.range.start);
                self.span_table.shift_ranges(shift_from, byte_delta)?;
            }
            let lr_list: Vec<Vec<ByteRange>> = extracted[prefix..new_mid_end]
                .iter()
                .map(|ext| compute_line_ranges_for_block(new_text, ext.range))
                .collect();
            let nodes: Vec<SpanNodeInput> = extracted[prefix..new_mid_end]
                .iter()
                .zip(lr_list.iter())
                .map(|(ext, lr)| to_span_node_input(ext, lr))
                .collect();
            let res = self.span_table.insert_between(left, right, &nodes, None)?;
            record_remaps(&mut remap_map, &res.remapped);
            new_mid_blocks = assign_spans_from_allocated(
                &extracted[prefix..new_mid_end],
                &lr_list,
                &res.allocated,
            );
        } else if old_mid_count > 0 && new_mid_count == 0 {
            // Pure deletion.
            for b in &self.blocks[prefix..old_mid_end] {
                let _ = self.span_table.remove_subtree(b.span_id)?;
            }
            if byte_delta != 0 {
                let shift_from = self
                    .blocks
                    .get(old_mid_end)
                    .map_or(edit_range.end, |b| b.range.start);
                self.span_table.shift_ranges(shift_from, byte_delta)?;
            }
        } else {
            // General middle window replacement.
            for b in &self.blocks[prefix..old_mid_end] {
                let _ = self.span_table.remove_subtree(b.span_id)?;
            }
            let left = prefix.checked_sub(1).and_then(|i| {
                self.blocks[i]
                    .line_spans
                    .last()
                    .map(|&(_, sid)| sid)
                    .or(Some(self.blocks[i].span_id))
            });
            let right = if old_mid_end < old_len {
                Some(self.blocks[old_mid_end].span_id)
            } else {
                None
            };
            if byte_delta != 0 {
                let shift_from = self
                    .blocks
                    .get(old_mid_end)
                    .map_or(edit_range.end, |b| b.range.start);
                self.span_table.shift_ranges(shift_from, byte_delta)?;
            }
            let lr_list: Vec<Vec<ByteRange>> = extracted[prefix..new_mid_end]
                .iter()
                .map(|ext| compute_line_ranges_for_block(new_text, ext.range))
                .collect();
            let nodes: Vec<SpanNodeInput> = extracted[prefix..new_mid_end]
                .iter()
                .zip(lr_list.iter())
                .map(|(ext, lr)| to_span_node_input(ext, lr))
                .collect();
            let res = self.span_table.insert_between(left, right, &nodes, None)?;
            record_remaps(&mut remap_map, &res.remapped);
            new_mid_blocks = assign_spans_from_allocated(
                &extracted[prefix..new_mid_end],
                &lr_list,
                &res.allocated,
            );
        }

        // Rebuild block vector preserving exact prefix and suffix SpanIds (with shifted ranges).
        let mut updated_blocks = Vec::with_capacity(new_len);
        for old_b in self.blocks.iter().take(prefix) {
            let mut b = old_b.clone();
            apply_remaps(&mut b, &remap_map);
            updated_blocks.push(b);
        }
        updated_blocks.extend(new_mid_blocks);
        for (i, new_ext) in extracted[new_mid_end..].iter().enumerate() {
            let mut b = self.blocks[old_mid_end + i].clone();
            b.range = new_ext.range;
            // Shift line spans cleanly.
            for (range, _) in &mut b.line_spans {
                if let (Some(s), Some(e)) = (
                    shift_usize(range.start, byte_delta),
                    shift_usize(range.end, byte_delta),
                ) && s <= e
                {
                    *range = ByteRange { start: s, end: e };
                }
            }
            apply_remaps(&mut b, &remap_map);
            updated_blocks.push(b);
        }

        self.blocks = updated_blocks;
        Ok(())
    }
}

fn record_remaps(map: &mut BTreeMap<SpanId, SpanId>, remapped: &[(SpanId, SpanId)]) {
    for &(old_id, new_id) in remapped {
        map.insert(old_id, new_id);
    }
}

fn apply_remaps(block: &mut RawBlock, remap: &BTreeMap<SpanId, SpanId>) {
    if remap.is_empty() {
        return;
    }
    if let Some(&new_id) = remap.get(&block.span_id) {
        block.span_id = new_id;
    }
    for (_, sid) in &mut block.line_spans {
        if let Some(&new_id) = remap.get(sid) {
            *sid = new_id;
        }
    }
}

fn to_span_node_input(ext: &ExtractedBlock, line_ranges: &[ByteRange]) -> SpanNodeInput {
    let children = line_ranges
        .iter()
        .copied()
        .map(SpanNodeInput::leaf)
        .collect();
    SpanNodeInput::branch(ext.range, children)
}

fn build_raw_block_from_ids(
    ext: &ExtractedBlock,
    line_ranges: &[ByteRange],
    ids: &[SpanId],
) -> RawBlock {
    let span_id = ids.first().copied().unwrap_or(SpanId::DETACHED);
    let mut line_spans = Vec::with_capacity(line_ranges.len());
    for (idx, &lr) in line_ranges.iter().enumerate() {
        let sid = ids.get(idx + 1).copied().unwrap_or(span_id);
        line_spans.push((lr, sid));
    }
    RawBlock {
        kind: ext.kind,
        in_document_body: ext.in_document_body,
        range: ext.range,
        content_hash: ext.content_hash,
        span_id,
        line_spans,
    }
}

fn assign_spans_from_allocated(
    extracted: &[ExtractedBlock],
    line_ranges_list: &[Vec<ByteRange>],
    allocated: &[SpanId],
) -> Vec<RawBlock> {
    let mut cursor = 0usize;
    let mut out = Vec::with_capacity(extracted.len());
    for (ext, lr) in extracted.iter().zip(line_ranges_list.iter()) {
        let needed = 1 + lr.len();
        let slice = allocated
            .get(cursor..cursor.saturating_add(needed))
            .unwrap_or(&[]);
        cursor = cursor.saturating_add(needed);
        out.push(build_raw_block_from_ids(ext, lr, slice));
    }
    out
}

fn assign_spans_from_entries(
    extracted: &[ExtractedBlock],
    line_ranges_list: &[Vec<ByteRange>],
    entries: &[hlx_span::SpanEntry],
) -> Vec<RawBlock> {
    let mut cursor = 0usize;
    let mut out = Vec::with_capacity(extracted.len());
    for (ext, lr) in extracted.iter().zip(line_ranges_list.iter()) {
        let parent_id = entries.get(cursor).map_or(SpanId::DETACHED, |e| e.span_id);
        cursor += 1;
        let mut line_spans = Vec::with_capacity(lr.len());
        for &r in lr {
            let sid = entries.get(cursor).map_or(parent_id, |e| e.span_id);
            cursor += 1;
            line_spans.push((r, sid));
        }
        out.push(RawBlock {
            kind: ext.kind,
            in_document_body: ext.in_document_body,
            range: ext.range,
            content_hash: ext.content_hash,
            span_id: parent_id,
            line_spans,
        });
    }
    out
}

pub(crate) fn shift_usize(value: usize, delta: isize) -> Option<usize> {
    let shifted = (value as i128) + (delta as i128);
    if shifted < 0 {
        None
    } else {
        usize::try_from(shifted).ok()
    }
}

/// Computes `(old_range, new_end_byte, replacement_str)` for `tree.edit(...)`.
fn compute_edit_span<'a>(
    old_text: &str,
    new_text: &'a str,
    edit_hint: Option<&EditSummary>,
) -> (Range<usize>, usize, &'a str) {
    // Use EditSummary when valid and within bounds.
    if let Some(hint) = edit_hint
        && hint.affected_range.start <= hint.affected_range.end
        && hint.affected_range.end <= old_text.len()
        && old_text.is_char_boundary(hint.affected_range.start)
        && old_text.is_char_boundary(hint.affected_range.end)
    {
        let start = hint.affected_range.start;
        let old_end = hint.affected_range.end;
        let new_end_i128 = (old_end as i128) + (hint.byte_delta as i128);
        if let Ok(new_end) = usize::try_from(new_end_i128)
            && new_end >= start
            && new_end <= new_text.len()
            && new_text.is_char_boundary(start)
            && new_text.is_char_boundary(new_end)
            && old_text.as_bytes()[..start] == new_text.as_bytes()[..start]
            && old_text.as_bytes()[old_end..] == new_text.as_bytes()[new_end..]
        {
            return (start..old_end, new_end, &new_text[start..new_end]);
        }
    }

    // Fallback: compute minimal UTF-8-aligned common prefix / suffix diff.
    let old_bytes = old_text.as_bytes();
    let new_bytes = new_text.as_bytes();
    let min_len = old_bytes.len().min(new_bytes.len());
    let mut prefix = 0usize;
    while prefix < min_len && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let mut suffix = 0usize;
    let max_suffix = min_len.saturating_sub(prefix);
    while suffix < max_suffix
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut old_end = old_bytes.len() - suffix;
    let mut new_end = new_bytes.len() - suffix;
    while old_end < old_bytes.len()
        && (!old_text.is_char_boundary(old_end) || !new_text.is_char_boundary(new_end))
    {
        old_end += 1;
        new_end += 1;
    }
    if new_end < prefix {
        new_end = prefix;
    }
    if old_end < prefix {
        old_end = prefix;
    }

    (prefix..old_end, new_end, &new_text[prefix..new_end])
}

pub(crate) fn split_paragraphs_on_blank_lines(
    text: &str,
    blocks: Vec<ExtractedBlock>,
) -> Vec<ExtractedBlock> {
    let mut result = Vec::with_capacity(blocks.len());
    for block in blocks {
        if block.kind != RawBlockKind::Paragraph {
            result.push(block);
            continue;
        }
        let slice = text.get(block.range.start..block.range.end).unwrap_or("");
        if !contains_blank_line(slice) {
            result.push(block);
            continue;
        }

        // Split on blank lines, preserving exact byte offsets.
        let mut cur_start = block.range.start;
        let mut pos = block.range.start;
        let mut line_iter = slice.split_inclusive('\n').peekable();
        let mut in_blank = false;
        let mut environment_end = block.range.start;
        while let Some(line) = line_iter.next() {
            let line_end = pos + line.len();
            // A blank line inside an environment belongs to it.
            let mut from = environment_end.max(pos);
            while let Some(begin) = text
                .get(from..line_end)
                .and_then(|rest| rest.find("\\begin{"))
            {
                from += begin;
                match text
                    .get(from..block.range.end)
                    .and_then(crate::eval::environment_len)
                {
                    Some(len) => {
                        environment_end = from + len;
                        from = environment_end;
                    }
                    None => from += 1,
                }
            }
            let is_blank = line.trim().is_empty() && line_end > environment_end;
            if is_blank {
                if !in_blank && pos > cur_start {
                    push_trimmed_block(
                        text,
                        cur_start,
                        pos,
                        RawBlockKind::Paragraph,
                        block.in_document_body,
                        &mut result,
                    );
                }
                in_blank = true;
            } else {
                if in_blank {
                    cur_start = pos;
                    in_blank = false;
                }
                if line_iter.peek().is_none() {
                    push_trimmed_block(
                        text,
                        cur_start,
                        line_end,
                        RawBlockKind::Paragraph,
                        block.in_document_body,
                        &mut result,
                    );
                }
            }
            pos = line_end;
        }
    }
    result
}

pub(crate) fn push_trimmed_block(
    text: &str,
    raw_start: usize,
    raw_end: usize,
    kind: RawBlockKind,
    in_document_body: bool,
    out: &mut Vec<ExtractedBlock>,
) {
    let raw_start = raw_start.min(text.len());
    let raw_end = raw_end.min(text.len());
    if raw_start >= raw_end {
        return;
    }
    let Some(slice) = text.get(raw_start..raw_end) else {
        return;
    };
    let leading_ws = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return;
    }
    let start = raw_start + leading_ws;
    let end = start + trimmed.len();
    let Ok(range) = ByteRange::new(start, end) else {
        return;
    };
    let content_hash = *blake3::hash(trimmed.as_bytes()).as_bytes();
    out.push(ExtractedBlock {
        kind,
        in_document_body,
        range,
        content_hash,
    });
}

fn compute_line_ranges_for_block(text: &str, range: ByteRange) -> Vec<ByteRange> {
    let slice = text.get(range.start..range.end).unwrap_or("");
    compute_line_ranges(range.start, slice)
}

fn compute_line_ranges(base_offset: usize, slice: &str) -> Vec<ByteRange> {
    let mut ranges = Vec::new();
    let mut pos = base_offset;
    for line in slice.split_inclusive('\n') {
        let trimmed_end = line.trim_end_matches(&['\r', '\n'][..]);
        let trimmed = trimmed_end.trim();
        if !trimmed.is_empty() {
            let lead = trimmed_end.len() - trimmed_end.trim_start().len();
            let s = pos + lead;
            let e = s + trimmed.len();
            if let Ok(br) = ByteRange::new(s, e) {
                ranges.push(br);
            }
        }
        pos += line.len();
    }
    if ranges.is_empty()
        && let Ok(br) = ByteRange::new(base_offset, base_offset + slice.len())
    {
        ranges.push(br);
    }
    ranges
}

pub(crate) fn has_blank_line_between(text: &str, prev_end: usize, next_start: usize) -> bool {
    if next_start <= prev_end {
        return false;
    }
    let Some(gap) = text.get(prev_end..next_start) else {
        return false;
    };
    let mut newline_count = 0usize;
    let mut seen_non_ws_since_nl = false;
    let mut in_comment = false;
    for ch in gap.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                newline_count += 1;
                seen_non_ws_since_nl = false;
            }
            continue;
        }
        match ch {
            '%' => {
                in_comment = true;
                seen_non_ws_since_nl = true;
            }
            '\n' => {
                if newline_count >= 1 && !seen_non_ws_since_nl {
                    return true;
                }
                newline_count += 1;
                seen_non_ws_since_nl = false;
            }
            ' ' | '\t' | '\r' => {}
            _ => {
                seen_non_ws_since_nl = true;
            }
        }
    }
    false
}

pub(crate) fn contains_blank_line(slice: &str) -> bool {
    let mut newline_count = 0usize;
    for ch in slice.chars() {
        match ch {
            '\n' => {
                newline_count += 1;
                if newline_count >= 2 {
                    return true;
                }
            }
            ' ' | '\t' | '\r' => {}
            _ => {
                newline_count = 0;
            }
        }
    }
    false
}

pub(crate) fn make_syntax_diagnostic(
    parsed: &ParsedFile,
    byte_offset: usize,
    code: DiagnosticCode,
    message: String,
) -> Diagnostic {
    let location: Option<SourceLocation> = parsed
        .line_index
        .source_location(parsed.file_id, byte_offset)
        .ok();
    let span = parsed
        .blocks
        .iter()
        .find(|b| b.range.start <= byte_offset && byte_offset <= b.range.end)
        .map_or_else(
            || {
                parsed
                    .span_table
                    .enclosing_span(byte_offset)
                    .unwrap_or(SpanId::DETACHED)
            },
            |b| b.span_for_offset(byte_offset),
        );
    Diagnostic::new(Severity::Error, code, span, location, message, None)
}

// ---------------------------------------------------------------------------
// CST -> RawBlock extraction
// ---------------------------------------------------------------------------

#[cfg(all(feature = "tree-sitter-parser", not(target_arch = "wasm32")))]
mod ts {
    use hlx_span::LineIndex;
    use tree_sitter::{Node, Point as TsPoint};

    use super::{
        Diagnostic, DiagnosticCode, ExtractedBlock, ParsedFile, RawBlockKind, contains_blank_line,
        has_blank_line_between, make_syntax_diagnostic, push_trimmed_block,
        split_paragraphs_on_blank_lines,
    };

    pub(super) fn byte_to_ts_point(line_index: &LineIndex, byte_offset: usize) -> TsPoint {
        let clamped = byte_offset.min(line_index.len());
        match line_index.offset_to_line_col(clamped) {
            Ok(lc) => TsPoint {
                row: lc.line as usize,
                column: lc.col_utf8 as usize,
            },
            Err(_) => TsPoint { row: 0, column: 0 },
        }
    }

    pub(super) fn extract_blocks(text: &str, root: Node<'_>) -> Vec<ExtractedBlock> {
        let mut out = Vec::new();
        let mut has_document_env = false;

        // Detect whether a `\begin{document}` exists anywhere at top-level.
        let mut cursor = root.walk();
        for child in root.children(&mut cursor) {
            if is_document_environment(text, child) {
                has_document_env = true;
                break;
            }
        }

        let mut in_body = !has_document_env;
        let mut para_start: Option<usize> = None;
        let mut para_end: usize = 0;

        let flush_para =
            |start: &mut Option<usize>, end: usize, body: bool, out: &mut Vec<ExtractedBlock>| {
                if let Some(s) = start.take() {
                    push_trimmed_block(text, s, end, RawBlockKind::Paragraph, body, out);
                }
            };

        let mut walker = root.walk();
        for child in root.children(&mut walker) {
            let kind = child.kind();
            if kind == "line_comment" || kind == "block_comment" {
                continue;
            }

            if is_document_environment(text, child) {
                flush_para(&mut para_start, para_end, in_body, &mut out);
                in_body = true;
                extract_document_body(text, child, &mut out);
                continue;
            }

            if kind == "text" && text_contains_block_child(text, child) {
                let mut tw = child.walk();
                for sub in child.children(&mut tw) {
                    let sk = sub.kind();
                    if sk == "line_comment" || sk == "block_comment" {
                        continue;
                    }
                    if is_preamble_node(text, sub) {
                        flush_para(&mut para_start, para_end, in_body, &mut out);
                        push_trimmed_block(
                            text,
                            sub.start_byte(),
                            sub.end_byte(),
                            RawBlockKind::Preamble,
                            in_body,
                            &mut out,
                        );
                    } else if is_standalone_command(text, sub) {
                        flush_para(&mut para_start, para_end, in_body, &mut out);
                        push_trimmed_block(
                            text,
                            sub.start_byte(),
                            sub.end_byte(),
                            RawBlockKind::Command,
                            in_body,
                            &mut out,
                        );
                    } else if is_block_env_or_math(text, sub) {
                        flush_para(&mut para_start, para_end, in_body, &mut out);
                        push_trimmed_block(
                            text,
                            sub.start_byte(),
                            sub.end_byte(),
                            classify_block_node(sk),
                            in_body,
                            &mut out,
                        );
                    } else {
                        if para_start.is_some()
                            && has_blank_line_between(text, para_end, sub.start_byte())
                        {
                            flush_para(&mut para_start, para_end, in_body, &mut out);
                        }
                        if para_start.is_none() {
                            para_start = Some(sub.start_byte());
                        }
                        para_end = sub.end_byte();
                    }
                }
                continue;
            }

            // Handle preamble & section containers.
            if is_section_container(kind) {
                flush_para(&mut para_start, para_end, in_body, &mut out);
                in_body = true;
                extract_section_container(text, child, &mut out);
                continue;
            }

            if is_preamble_node(text, child) {
                flush_para(&mut para_start, para_end, in_body, &mut out);
                push_trimmed_block(
                    text,
                    child.start_byte(),
                    child.end_byte(),
                    RawBlockKind::Preamble,
                    in_body,
                    &mut out,
                );
                continue;
            }

            if is_block_env_or_math(text, child) {
                flush_para(&mut para_start, para_end, in_body, &mut out);
                push_block_or_split_error_env(text, child, in_body, &mut out);
                continue;
            }

            if is_standalone_command(text, child) {
                flush_para(&mut para_start, para_end, in_body, &mut out);
                push_trimmed_block(
                    text,
                    child.start_byte(),
                    child.end_byte(),
                    RawBlockKind::Command,
                    in_body,
                    &mut out,
                );
                continue;
            }

            // Inline / paragraph content.
            if let Some(prev_end) = Some(para_end)
                && para_start.is_some()
                && has_blank_line_between(text, prev_end, child.start_byte())
            {
                flush_para(&mut para_start, prev_end, in_body, &mut out);
            }
            if para_start.is_none() {
                para_start = Some(child.start_byte());
            }
            para_end = child.end_byte();
        }

        flush_para(&mut para_start, para_end, in_body, &mut out);

        // Split any recovered paragraph block that contains internal blank lines (e.g., inside ERROR nodes).
        split_paragraphs_on_blank_lines(text, absorb_definition_bodies(text, out))
    }

    /// Gives each `\def` its body: the grammar ends the definition after the macro name, which
    /// leaves the body as text.
    fn absorb_definition_bodies(text: &str, blocks: Vec<ExtractedBlock>) -> Vec<ExtractedBlock> {
        let no_macros = crate::macros::MacroEnv::new();
        let mut out = Vec::with_capacity(blocks.len());
        let mut absorbed_to = 0usize;
        for block in blocks {
            let (start, end) = (block.range.start, block.range.end);
            if start < absorbed_to {
                push_trimmed_block(
                    text,
                    absorbed_to,
                    end.max(absorbed_to),
                    block.kind,
                    block.in_document_body,
                    &mut out,
                );
                continue;
            }
            let source = text.get(start..).unwrap_or("");
            let is_def = block.kind == RawBlockKind::Preamble
                && ["\\def\\", "\\gdef\\", "\\edef\\", "\\xdef\\"]
                    .iter()
                    .any(|command| source.starts_with(command));
            if is_def
                && let Some((_, len)) = crate::macros::parse_definition(source, &no_macros)
                && start + len > end
            {
                absorbed_to = start + len;
                push_trimmed_block(
                    text,
                    start,
                    absorbed_to,
                    block.kind,
                    block.in_document_body,
                    &mut out,
                );
                continue;
            }
            out.push(block);
        }
        out
    }

    fn extract_document_body(text: &str, doc_env: Node<'_>, out: &mut Vec<ExtractedBlock>) {
        let mut para_start: Option<usize> = None;
        let mut para_end: usize = 0;

        let flush_para = |start: &mut Option<usize>, end: usize, out: &mut Vec<ExtractedBlock>| {
            if let Some(s) = start.take() {
                push_trimmed_block(text, s, end, RawBlockKind::Paragraph, true, out);
            }
        };

        let mut skip_before = doc_env.start_byte();
        let mut skip_after = doc_env.end_byte();
        if doc_env.kind() == "ERROR" {
            let slice = node_text(text, doc_env);
            if let Some(pos) = slice.find("\\begin{document}") {
                skip_before = doc_env.start_byte() + pos + "\\begin{document}".len();
            }
            if let Some(pos) = slice.rfind("\\end{document}") {
                skip_after = doc_env.start_byte() + pos;
            }
        }

        let mut walker = doc_env.walk();
        for child in doc_env.children(&mut walker) {
            let kind = child.kind();
            if kind == "begin" || kind == "end" || kind == "line_comment" || kind == "block_comment"
            {
                continue;
            }
            if doc_env.kind() == "ERROR"
                && (child.end_byte() <= skip_before || child.start_byte() >= skip_after)
            {
                continue;
            }

            extract_body_node(text, child, &mut para_start, &mut para_end, out);
        }

        flush_para(&mut para_start, para_end, out);
        if doc_env.kind() == "ERROR" {
            for b in out.iter_mut() {
                if b.range.end > skip_after && b.range.start < skip_after {
                    let trimmed = text[b.range.start..skip_after].trim_end();
                    let new_end = b.range.start + trimmed.len();
                    if let Ok(r) = hlx_span::ByteRange::new(b.range.start, new_end) {
                        b.range = r;
                        b.content_hash = *blake3::hash(trimmed.as_bytes()).as_bytes();
                    }
                }
            }
        }
    }

    fn extract_section_container(text: &str, sec_node: Node<'_>, out: &mut Vec<ExtractedBlock>) {
        let mut header_start: Option<usize> = None;
        let mut header_end: usize = sec_node.start_byte();
        let mut header_flushed = false;
        let mut para_start: Option<usize> = None;
        let mut para_end: usize = 0;

        let mut walker = sec_node.walk();
        for child in sec_node.children(&mut walker) {
            let kind = child.kind();

            if !header_flushed {
                if matches!(kind, "curly_group" | "brack_group")
                    || is_section_command_token(kind, text, child)
                {
                    if header_start.is_none() {
                        header_start = Some(child.start_byte());
                    }
                    header_end = child.end_byte();
                    if kind == "curly_group" {
                        if let Some(hs) = header_start.take() {
                            push_trimmed_block(
                                text,
                                hs,
                                header_end,
                                RawBlockKind::Heading,
                                true,
                                out,
                            );
                        }
                        header_flushed = true;
                    }
                    continue;
                }
                if let Some(hs) = header_start.take() {
                    push_trimmed_block(text, hs, header_end, RawBlockKind::Heading, true, out);
                }
                header_flushed = true;
            }

            if kind == "line_comment" || kind == "block_comment" {
                continue;
            }
            extract_body_node(text, child, &mut para_start, &mut para_end, out);
        }

        if !header_flushed && let Some(hs) = header_start.take() {
            push_trimmed_block(text, hs, header_end, RawBlockKind::Heading, true, out);
        }
        if let Some(s) = para_start.take() {
            push_trimmed_block(text, s, para_end, RawBlockKind::Paragraph, true, out);
        }
    }

    fn is_section_command_token(kind: &str, text: &str, node: Node<'_>) -> bool {
        if kind == "command_name" {
            return true;
        }
        let slice = node_text(text, node);
        matches!(
            slice,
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

    fn extract_body_node(
        text: &str,
        child: Node<'_>,
        para_start: &mut Option<usize>,
        para_end: &mut usize,
        out: &mut Vec<ExtractedBlock>,
    ) {
        let kind = child.kind();

        let flush = |ps: &mut Option<usize>, pe: usize, out: &mut Vec<ExtractedBlock>| {
            if let Some(s) = ps.take() {
                push_trimmed_block(text, s, pe, RawBlockKind::Paragraph, true, out);
            }
        };

        if kind == "text" && text_contains_block_child(text, child) {
            let mut tw = child.walk();
            for sub in child.children(&mut tw) {
                if sub.kind() == "line_comment" || sub.kind() == "block_comment" {
                    continue;
                }
                extract_body_node(text, sub, para_start, para_end, out);
            }
            return;
        }

        if is_section_container(kind) {
            flush(para_start, *para_end, out);
            extract_section_container(text, child, out);
            return;
        }

        if is_preamble_node(text, child) {
            flush(para_start, *para_end, out);
            push_trimmed_block(
                text,
                child.start_byte(),
                child.end_byte(),
                RawBlockKind::Preamble,
                true,
                out,
            );
            return;
        }

        if is_block_env_or_math(text, child) {
            flush(para_start, *para_end, out);
            push_block_or_split_error_env(text, child, true, out);
            return;
        }

        if kind == "ERROR" && text_contains_block_child(text, child) {
            let mut tw = child.walk();
            for sub in child.children(&mut tw) {
                if sub.kind() == "line_comment" || sub.kind() == "block_comment" {
                    continue;
                }
                extract_body_node(text, sub, para_start, para_end, out);
            }
            return;
        }

        if is_standalone_command(text, child) {
            flush(para_start, *para_end, out);
            push_trimmed_block(
                text,
                child.start_byte(),
                child.end_byte(),
                RawBlockKind::Command,
                true,
                out,
            );
            return;
        }

        // Recurse into ERROR nodes that swallowed multiple paragraphs/sections when possible.
        if kind == "ERROR" && has_blank_line_inside(text, child.start_byte(), child.end_byte()) {
            flush(para_start, *para_end, out);
            push_trimmed_block(
                text,
                child.start_byte(),
                child.end_byte(),
                RawBlockKind::Paragraph,
                true,
                out,
            );
            return;
        }

        if para_start.is_some() && has_blank_line_between(text, *para_end, child.start_byte()) {
            flush(para_start, *para_end, out);
        }
        if para_start.is_none() {
            *para_start = Some(child.start_byte());
        }
        *para_end = child.end_byte();
    }

    fn might_contain_block_cmd(slice: &str) -> bool {
        if slice.contains("\\[") || slice.contains("$$") {
            return true;
        }
        let mut rem = slice;
        while let Some(pos) = rem.find('\\') {
            let after = &rem[pos + 1..];
            let hit = matches!(
                after.as_bytes().first().copied(),
                Some(
                    b's' | b'c'
                        | b'p'
                        | b'b'
                        | b'n'
                        | b'm'
                        | b't'
                        | b'i'
                        | b'r'
                        | b'u'
                        | b'd'
                        | b'a'
                        | b'g'
                        | b'o'
                )
            ) && (after.starts_with("section")
                || after.starts_with("subsection")
                || after.starts_with("subsubsection")
                || after.starts_with("chapter")
                || after.starts_with("part")
                || after.starts_with("begin")
                || after.starts_with("newpage")
                || after.starts_with("clearpage")
                || after.starts_with("pagebreak")
                || after.starts_with("maketitle")
                || after.starts_with("tableofcontents")
                || after.starts_with("input")
                || after.starts_with("include")
                || after.starts_with("newcommand")
                || after.starts_with("renewcommand")
                || after.starts_with("providecommand")
                || after.starts_with("usepackage")
                || after.starts_with("documentclass")
                || after.starts_with("bibliography")
                || after.starts_with("bibliographystyle")
                || after.starts_with("addbibresource")
                || after.starts_with("printbibliography")
                || after.starts_with("title")
                || after.starts_with("author")
                || after.starts_with("date")
                || after.starts_with("geometry")
                || after.starts_with("twocolumn")
                || after.starts_with("onecolumn")
                || after.starts_with("balance")
                || after.starts_with("setlength"));
            if hit {
                return true;
            }
            rem = after;
        }
        false
    }

    fn text_contains_block_child(text: &str, node: Node<'_>) -> bool {
        if !might_contain_block_cmd(node_text(text, node)) {
            return false;
        }

        let mut w = node.walk();
        for sub in node.children(&mut w) {
            let sk = sub.kind();
            if is_section_container(sk)
                || is_preamble_node(text, sub)
                || is_block_env_or_math(text, sub)
                || is_standalone_command(text, sub)
                || ((sk == "text" || sk == "ERROR") && text_contains_block_child(text, sub))
            {
                return true;
            }
        }
        false
    }

    fn is_section_container(kind: &str) -> bool {
        matches!(
            kind,
            "part" | "chapter" | "section" | "subsection" | "subsubsection"
        )
    }

    fn is_document_environment(text: &str, node: Node<'_>) -> bool {
        match node.kind() {
            "generic_environment" => environment_name(text, node).as_deref() == Some("document"),
            "ERROR" => {
                let t = node_text(text, node).trim_start();
                t.starts_with("\\begin{document}")
            }
            _ => false,
        }
    }

    fn environment_name(text: &str, node: Node<'_>) -> Option<String> {
        let begin = node.child_by_field_name("begin")?;
        let name_group = begin.child_by_field_name("name")?;
        let raw = node_text(text, name_group);
        let inner = raw.trim().strip_prefix('{')?.strip_suffix('}')?;
        Some(inner.trim().to_owned())
    }

    fn is_preamble_node(text: &str, node: Node<'_>) -> bool {
        match node.kind() {
            "class_include"
            | "package_include"
            | "biblatex_include"
            | "bibstyle_include"
            | "title_declaration"
            | "author_declaration"
            | "new_command_definition"
            | "old_command_definition"
            | "let_command_definition"
            | "environment_definition"
            | "color_definition" => true,
            "generic_command" => {
                let cmd = node
                    .child_by_field_name("command")
                    .map_or("", |n| node_text(text, n));
                matches!(
                    cmd,
                    "\\date"
                        | "\\geometry"
                        | "\\bibliographystyle"
                        | "\\addbibresource"
                        | "\\setlength"
                )
            }
            _ => false,
        }
    }

    fn is_block_env_or_math(text: &str, node: Node<'_>) -> bool {
        match node.kind() {
            "generic_environment"
            | "math_environment"
            | "verbatim_environment"
            | "listing_environment"
            | "minted_environment"
            | "comment_environment"
            | "displayed_equation" => true,
            "ERROR" => {
                let t = node_text(text, node).trim_start();
                (t.starts_with("\\begin{") && !t.starts_with("\\begin{document}"))
                    || t.starts_with("\\[")
                    || t.starts_with("$$")
            }
            _ => false,
        }
    }

    fn classify_block_node(kind: &str) -> RawBlockKind {
        match kind {
            "math_environment" | "displayed_equation" => RawBlockKind::DisplayMath,
            _ => RawBlockKind::Environment,
        }
    }

    fn push_block_or_split_error_env(
        text: &str,
        node: Node<'_>,
        in_body: bool,
        out: &mut Vec<ExtractedBlock>,
    ) {
        let start = node.start_byte();
        let end = node.end_byte();
        if let Some(slice) = text.get(start..end) {
            let trimmed = slice.trim_start();
            let is_unclosed = !has_matching_end_delimiter(trimmed);
            if is_unclosed
                && let Some((bl_rel_start, bl_rel_end)) = find_first_blank_line_span(slice)
            {
                let first_kind = if trimmed.starts_with("\\[") || trimmed.starts_with("$$") {
                    RawBlockKind::DisplayMath
                } else {
                    RawBlockKind::Environment
                };
                push_trimmed_block(text, start, start + bl_rel_start, first_kind, in_body, out);
                push_trimmed_block(
                    text,
                    start + bl_rel_end,
                    end,
                    RawBlockKind::Paragraph,
                    in_body,
                    out,
                );
                return;
            }
            if node.kind() == "ERROR" && (trimmed.starts_with("\\[") || trimmed.starts_with("$$")) {
                push_trimmed_block(text, start, end, RawBlockKind::DisplayMath, in_body, out);
                return;
            }
        }
        let bkind = classify_block_node(node.kind());
        push_trimmed_block(text, start, end, bkind, in_body, out);
    }

    fn has_matching_end_delimiter(trimmed: &str) -> bool {
        if let Some(after) = trimmed.strip_prefix("\\begin{")
            && let Some(close) = after.find('}')
        {
            let name = after[..close].trim();
            return trimmed.contains(&format!("\\end{{{name}}}"));
        }
        if let Some(after) = trimmed.strip_prefix("\\[") {
            return after.contains("\\]");
        }
        if let Some(after) = trimmed.strip_prefix("$$") {
            return after.contains("$$");
        }
        false
    }

    fn find_first_blank_line_span(slice: &str) -> Option<(usize, usize)> {
        let bytes = slice.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                let line_break_pos = i;
                let mut j = i + 1;
                let mut found_second_nl = false;
                let mut after_blank = j;
                while j < bytes.len() {
                    match bytes[j] {
                        b' ' | b'\t' | b'\r' => j += 1,
                        b'\n' => {
                            found_second_nl = true;
                            j += 1;
                            after_blank = j;
                        }
                        _ => break,
                    }
                }
                if found_second_nl {
                    return Some((line_break_pos, after_blank));
                }
            }
            i += 1;
        }
        None
    }

    fn is_standalone_command(text: &str, node: Node<'_>) -> bool {
        match node.kind() {
            "latex_include" | "bibtex_include" => true,
            "generic_command" => {
                let cmd = node
                    .child_by_field_name("command")
                    .map_or("", |n| node_text(text, n));
                matches!(
                    cmd,
                    "\\maketitle"
                        | "\\tableofcontents"
                        | "\\newpage"
                        | "\\clearpage"
                        | "\\pagebreak"
                        | "\\bibliography"
                        | "\\printbibliography"
                        | "\\twocolumn"
                        | "\\onecolumn"
                        | "\\balance"
                )
            }
            _ => false,
        }
    }

    fn has_blank_line_inside(text: &str, start: usize, end: usize) -> bool {
        text.get(start..end).is_some_and(contains_blank_line)
    }

    fn node_text<'a>(text: &'a str, node: Node<'_>) -> &'a str {
        text.get(node.start_byte()..node.end_byte()).unwrap_or("")
    }

    // ---------------------------------------------------------------------------
    // Error-resilient syntax diagnostic collection
    // ---------------------------------------------------------------------------

    pub(super) fn collect_syntax_diagnostics(parsed: &ParsedFile) -> Vec<Diagnostic> {
        let root = parsed.tree.root_node();
        if !root.has_error() {
            return Vec::new();
        }

        let mut diags = Vec::new();
        let mut reported_offsets = Vec::new();
        visit_errors(parsed, root, &mut diags, &mut reported_offsets);

        // Also scan for clearly unclosed `{` braces if tree-sitter only marked MISSING `}`.
        scan_unclosed_braces(parsed, &mut diags, &mut reported_offsets);

        diags
    }

    fn visit_errors(
        parsed: &ParsedFile,
        node: Node<'_>,
        diags: &mut Vec<Diagnostic>,
        reported: &mut Vec<usize>,
    ) {
        if !node.has_error() {
            return;
        }

        if node.is_missing() {
            let offset = node.start_byte().min(parsed.text.len());
            if !reported.contains(&offset) {
                reported.push(offset);
                let kind = node.kind();
                let (code, msg) = if kind == "}" {
                    (
                        DiagnosticCode::UnclosedGroup,
                        "missing closing brace `}`".to_owned(),
                    )
                } else if kind == "end" || kind.contains("end") {
                    (
                        DiagnosticCode::UnclosedEnvironment,
                        format!("missing closing `{kind}`"),
                    )
                } else {
                    (
                        DiagnosticCode::SyntaxError,
                        format!("missing expected token `{kind}`"),
                    )
                };
                diags.push(make_syntax_diagnostic(parsed, offset, code, msg));
            }
            return;
        }

        if node.is_error() {
            let offset = node.start_byte().min(parsed.text.len());
            if !reported.contains(&offset) {
                reported.push(offset);
                let snippet = node_text(parsed.text.as_ref(), node);
                let (code, msg, diag_offset) =
                    classify_error_snippet(parsed.text.as_ref(), offset, snippet);
                if !reported.contains(&diag_offset) {
                    reported.push(diag_offset);
                }
                diags.push(make_syntax_diagnostic(parsed, diag_offset, code, msg));
            }
            return;
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() {
                visit_errors(parsed, child, diags, reported);
            }
        }
    }

    fn classify_error_snippet(
        text: &str,
        start_offset: usize,
        snippet: &str,
    ) -> (DiagnosticCode, String, usize) {
        if let Some(brace_pos) = snippet.find('{')
            && !snippet[brace_pos..].contains('}')
        {
            return (
                DiagnosticCode::UnclosedGroup,
                "unclosed `{` brace group".to_owned(),
                start_offset + brace_pos,
            );
        }
        if snippet.contains("\\begin{") && !snippet.contains("\\end{") {
            return (
                DiagnosticCode::UnclosedEnvironment,
                "unclosed LaTeX environment".to_owned(),
                start_offset,
            );
        }
        let _ = text;
        let preview: String = snippet.chars().take(32).collect();
        let preview = preview.replace('\n', " ");
        (
            DiagnosticCode::SyntaxError,
            format!("syntax error near `{preview}`"),
            start_offset,
        )
    }

    fn scan_unclosed_braces(
        parsed: &ParsedFile,
        diags: &mut Vec<Diagnostic>,
        reported: &mut Vec<usize>,
    ) {
        let text = parsed.text.as_ref();
        let mut stack: Vec<usize> = Vec::new();
        let mut in_comment = false;
        let mut escaped = false;
        let mut in_verbatim = false;

        for (idx, ch) in text.char_indices() {
            if in_comment {
                if ch == '\n' {
                    in_comment = false;
                }
                continue;
            }
            if in_verbatim {
                if ch == '\\' && text[idx..].starts_with("\\end{verbatim}") {
                    in_verbatim = false;
                }
                continue;
            }
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => {
                    if text[idx..].starts_with("\\begin{verbatim}") {
                        in_verbatim = true;
                    } else {
                        escaped = true;
                    }
                }
                '%' => in_comment = true,
                '{' => stack.push(idx),
                '}' => {
                    let _ = stack.pop();
                }
                _ => {}
            }
        }

        for open_offset in stack {
            // Avoid duplicating a diagnostic already reported at the exact same location.
            if reported.contains(&open_offset) {
                continue;
            }
            // Replace generic syntax errors at the same line if we found the exact `{` offset.
            if let Ok(loc) = parsed
                .line_index
                .source_location(parsed.file_id, open_offset)
            {
                let already_unclosed_on_line = diags.iter().any(|d| {
                    d.code == DiagnosticCode::UnclosedGroup
                        && d.location.is_some_and(|l| l.line == loc.line)
                });
                if !already_unclosed_on_line {
                    reported.push(open_offset);
                    diags.push(make_syntax_diagnostic(
                        parsed,
                        open_offset,
                        DiagnosticCode::UnclosedGroup,
                        "unclosed `{` brace group".to_owned(),
                    ));
                }
            }
        }
    }
}
