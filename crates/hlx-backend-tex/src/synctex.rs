//! Streaming SyncTeX parser and `SpanId` correlator.
//!
//! Emits each [`SyncTexSheet`] immediately when its closing `}<page>` line arrives without
//! waiting for `<Postamble>` or EOF.

use std::collections::BTreeMap;

use hlx_scene::{ItemId, PageScene, SceneKind};
use hlx_span::{ByteRange, LineIndex, SpanId, SpanTable};
use hlx_vfs::{ContentHash, FileId, Vfs};

use crate::error::TexBridgeError;

/// Default SyncTeX scaled-point-to-PDF-point conversion factor (`72.0 / (72.27 * 65536)`).
const DEFAULT_SYNCTEX_TO_PT: f64 = 72.0 / (72.27 * 65536.0);

/// Kind of SyncTeX layout record inside a shipped-out sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTexNodeKind {
    /// Vertical box (`[`).
    VBox,
    /// Horizontal box (`(`).
    HBox,
    /// Current node (`x`).
    Current,
    /// Kern node (`k`).
    Kern,
    /// Glue node (`g`).
    Glue,
    /// Math node (`$`).
    Math,
    /// Void vertical/horizontal box (`v` / `h`).
    VoidBox,
}

/// Single parsed SyncTeX node mapped to source `(input_tag, line, column)` and page coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncTexNode {
    /// Record kind.
    pub kind: SyncTexNodeKind,
    /// SyncTeX `Input:<tag>:<path>` identifier.
    pub input_tag: u32,
    /// 1-based source line number.
    pub line: u32,
    /// 0-based or 1-based source column number when provided.
    pub column: u32,
    /// Horizontal coordinate in PDF points (`pt`).
    pub h_pt: f64,
    /// Vertical baseline coordinate in PDF points (`pt`).
    pub v_pt: f64,
    /// Optional width in PDF points (`pt`).
    pub width_pt: f64,
    /// Optional height above baseline in PDF points (`pt`).
    pub height_pt: f64,
    /// Optional depth below baseline in PDF points (`pt`).
    pub depth_pt: f64,
}

/// Completed SyncTeX sheet emitted immediately upon seeing `}<page>`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncTexSheet {
    /// 1-based sheet/page number from `{<page>` / `}<page>`.
    pub page: u32,
    /// All parsed SyncTeX nodes belonging to this sheet.
    pub nodes: Vec<SyncTexNode>,
}

/// Streaming line-oriented SyncTeX parser that never waits for `<Postamble>`.
#[derive(Debug, Clone)]
pub struct SyncTexStream {
    partial_line: Vec<u8>,
    line_number: usize,
    inputs: BTreeMap<u32, String>,
    unit: f64,
    magnification: f64,
    x_offset_sp: f64,
    y_offset_sp: f64,
    current_sheet: Option<SyncTexSheet>,
}

impl Default for SyncTexStream {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncTexStream {
    /// Creates a new empty [`SyncTexStream`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            partial_line: Vec::new(),
            line_number: 0,
            inputs: BTreeMap::new(),
            unit: 1.0,
            magnification: 1000.0,
            x_offset_sp: 0.0,
            y_offset_sp: 0.0,
            current_sheet: None,
        }
    }

    /// Resets the parser state for a fresh worker stream.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Returns the map of `Input:<tag>:<path>` declarations observed so far.
    #[must_use]
    pub fn inputs(&self) -> &BTreeMap<u32, String> {
        &self.inputs
    }

    /// Feeds an arbitrary chunk of SyncTeX bytes and returns every sheet closed (`}`) in this
    /// chunk.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<SyncTexSheet>, TexBridgeError> {
        let mut sheets = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                let raw = std::mem::take(&mut self.partial_line);
                self.line_number = self.line_number.saturating_add(1);
                let line = String::from_utf8_lossy(&raw);
                let line = line.strip_suffix('\r').unwrap_or(&line);
                if let Some(sheet) = self.parse_line(line)? {
                    sheets.push(sheet);
                }
            } else {
                self.partial_line.push(byte);
            }
        }
        Ok(sheets)
    }

    fn scale_to_pt(&self, raw: f64) -> f64 {
        raw * self.unit * (self.magnification / 1000.0) * DEFAULT_SYNCTEX_TO_PT
    }

    fn parse_line(&mut self, line: &str) -> Result<Option<SyncTexSheet>, TexBridgeError> {
        if line.is_empty() {
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("Input:") {
            let Some((tag_str, path)) = rest.split_once(':') else {
                return Err(TexBridgeError::SyncTexParse {
                    line: self.line_number,
                    message: format!("malformed Input record: `{line}`"),
                });
            };
            let tag = tag_str
                .trim()
                .parse::<u32>()
                .map_err(|_| TexBridgeError::SyncTexParse {
                    line: self.line_number,
                    message: format!("invalid Input tag `{tag_str}`"),
                })?;
            self.inputs.insert(tag, path.trim().to_owned());
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("Unit:") {
            if let Ok(u) = rest.trim().parse::<f64>()
                && u.is_finite()
                && u > 0.0
            {
                self.unit = u;
            }
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("Magnification:") {
            if let Ok(m) = rest.trim().parse::<f64>()
                && m.is_finite()
                && m > 0.0
            {
                self.magnification = m;
            }
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("X Offset:") {
            if let Ok(x) = rest.trim().parse::<f64>()
                && x.is_finite()
            {
                self.x_offset_sp = x;
            }
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("Y Offset:") {
            if let Ok(y) = rest.trim().parse::<f64>()
                && y.is_finite()
            {
                self.y_offset_sp = y;
            }
            return Ok(None);
        }
        if line.starts_with("SyncTeX Version:")
            || line.starts_with("Output:")
            || line.starts_with("Content:")
            || line.starts_with("Postamble:")
            || line.starts_with("Count:")
            || line.starts_with("Post scriptum:")
            || line.starts_with('!')
        {
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix('{') {
            let page = rest
                .trim()
                .parse::<u32>()
                .map_err(|_| TexBridgeError::SyncTexParse {
                    line: self.line_number,
                    message: format!("invalid sheet open `{line}`"),
                })?;
            self.current_sheet = Some(SyncTexSheet {
                page,
                nodes: Vec::new(),
            });
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix('}') {
            let page = rest
                .trim()
                .parse::<u32>()
                .map_err(|_| TexBridgeError::SyncTexParse {
                    line: self.line_number,
                    message: format!("invalid sheet close `{line}`"),
                })?;
            let sheet = self.current_sheet.take().unwrap_or(SyncTexSheet {
                page,
                nodes: Vec::new(),
            });
            return Ok(Some(sheet));
        }
        if line == "]" || line == ")" {
            return Ok(None);
        }

        let Some(first) = line.as_bytes().first().copied() else {
            return Ok(None);
        };
        let kind = match first {
            b'[' => SyncTexNodeKind::VBox,
            b'(' => SyncTexNodeKind::HBox,
            b'x' => SyncTexNodeKind::Current,
            b'k' => SyncTexNodeKind::Kern,
            b'g' => SyncTexNodeKind::Glue,
            b'$' => SyncTexNodeKind::Math,
            b'v' | b'h' => SyncTexNodeKind::VoidBox,
            _ => return Ok(None),
        };

        if let Some(node) = self.parse_node(kind, &line[1..])
            && let Some(sheet) = &mut self.current_sheet
        {
            sheet.nodes.push(node);
        }
        Ok(None)
    }

    fn parse_node(&self, kind: SyncTexNodeKind, body: &str) -> Option<SyncTexNode> {
        // Format: <tag>,<line>[,<col>]:<h>,<v>[:<W>,<H>,<D>]
        let mut sections = body.split(':');
        let src_part = sections.next()?;
        let pos_part = sections.next()?;
        let size_part = sections.next();

        let mut src_fields = src_part.split(',');
        let input_tag = src_fields.next()?.trim().parse::<u32>().ok()?;
        let line = src_fields.next()?.trim().parse::<u32>().ok()?;
        let column = src_fields
            .next()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);

        let mut pos_fields = pos_part.split(',');
        let h_raw = pos_fields.next()?.trim().parse::<f64>().ok()?;
        let v_raw = pos_fields.next()?.trim().parse::<f64>().ok()?;
        if !h_raw.is_finite() || !v_raw.is_finite() {
            return None;
        }

        let (width_pt, height_pt, depth_pt) = if let Some(sz) = size_part {
            let mut sz_fields = sz.split(',');
            let w = sz_fields
                .next()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            let h = sz_fields
                .next()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            let d = sz_fields
                .next()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(0.0);
            (
                self.scale_to_pt(w.max(0.0)),
                self.scale_to_pt(h.max(0.0)),
                self.scale_to_pt(d.max(0.0)),
            )
        } else {
            (0.0, 0.0, 0.0)
        };

        Some(SyncTexNode {
            kind,
            input_tag,
            line,
            column,
            h_pt: self.scale_to_pt(h_raw + self.x_offset_sp),
            v_pt: self.scale_to_pt(v_raw + self.y_offset_sp),
            width_pt,
            height_pt,
            depth_pt,
        })
    }
}

#[derive(Debug, Clone)]
struct IndexedFileSpans {
    hash: ContentHash,
    line_index: LineIndex,
    span_table: SpanTable,
}

/// Per-file cache of [`LineIndex`] and line-granularity [`SpanTable`]s used to map SyncTeX
/// `(file, line, col)` coordinates and `.log` diagnostics into stable [`SpanId`]s.
#[derive(Debug, Clone, Default)]
pub struct SourceSpanStore {
    files: BTreeMap<FileId, IndexedFileSpans>,
}

impl SourceSpanStore {
    /// Creates an empty [`SourceSpanStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all cached file indices.
    pub fn clear(&mut self) {
        self.files.clear();
    }

    /// Ensures `file_id` is indexed at its current VFS content hash.
    pub fn ensure_indexed(&mut self, file_id: FileId, vfs: &Vfs) -> Result<(), TexBridgeError> {
        let resolved = vfs.read(file_id)?;
        if self
            .files
            .get(&file_id)
            .is_some_and(|entry| entry.hash == resolved.hash)
        {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&resolved.bytes);
        let line_index = LineIndex::new(&text);
        let line_count = line_index.line_count();
        let mut ranges = Vec::with_capacity(line_count as usize);
        for line in 0..line_count {
            let start = line_index.line_col_utf8_to_offset(line, 0).unwrap_or(0);
            let end = if line + 1 < line_count {
                line_index
                    .line_col_utf8_to_offset(line + 1, 0)
                    .unwrap_or(text.len())
            } else {
                text.len()
            };
            ranges.push(ByteRange::new(start, end.max(start))?);
        }
        let span_table = SpanTable::from_ranges(file_id, &ranges)?;
        self.files.insert(
            file_id,
            IndexedFileSpans {
                hash: resolved.hash,
                line_index,
                span_table,
            },
        );
        Ok(())
    }

    /// Resolves a 1-based `(line, col)` in `file_id` to its enclosing [`SpanId`].
    pub fn span_for_line_col(
        &mut self,
        file_id: FileId,
        line_1based: u32,
        col_utf8: u32,
        vfs: &Vfs,
    ) -> Result<SpanId, TexBridgeError> {
        self.ensure_indexed(file_id, vfs)?;
        let Some(entry) = self.files.get(&file_id) else {
            return Ok(SpanId::DETACHED);
        };
        let line_0 = line_1based
            .saturating_sub(1)
            .min(entry.line_index.line_count().saturating_sub(1));
        let offset = entry
            .line_index
            .line_col_utf8_to_offset(line_0, col_utf8)
            .or_else(|_| entry.line_index.line_col_utf8_to_offset(line_0, 0))
            .unwrap_or(0);
        // Every line has one span, so the search is only needed for offsets outside the line.
        Ok(entry
            .span_table
            .entries()
            .get(line_0 as usize)
            .filter(|span| span.range.contains_offset(offset))
            .map(|span| span.span_id)
            .or_else(|| entry.span_table.enclosing_span(offset))
            .unwrap_or(SpanId::DETACHED))
    }

    /// Returns a cloned snapshot of the [`SpanTable`] for `file_id`, if indexed.
    #[must_use]
    pub fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.files.get(&file_id).map(|e| e.span_table.snapshot())
    }

    /// Returns a cloned snapshot of the [`LineIndex`] for `file_id`, if indexed.
    #[must_use]
    pub fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.files.get(&file_id).map(|e| e.line_index.snapshot())
    }
}

/// Correlates every item in `page` against the nearest node in `sheet` and attaches resolved
/// [`SpanId`]s and deterministic [`ItemId`]s, neither of which the page hashes cover.
pub fn correlate_page_with_synctex(
    page: &mut PageScene,
    sheet: &SyncTexSheet,
    inputs: &BTreeMap<u32, String>,
    vfs: &Vfs,
    root_file: Option<FileId>,
    spans: &mut SourceSpanStore,
) -> Result<(), TexBridgeError> {
    if sheet.nodes.is_empty() {
        return Ok(());
    }

    let mut tag_to_file: BTreeMap<u32, FileId> = BTreeMap::new();
    for (&tag, path) in inputs {
        if let Some(fid) = resolve_synctex_input_file(path, root_file, vfs) {
            tag_to_file.insert(tag, fid);
        }
    }

    let nodes = NodesByHeight::new(&sheet.nodes);
    let mut span_occurrences: BTreeMap<SpanId, u32> = BTreeMap::new();
    for item in &mut page.items {
        let anchor = match &item.kind {
            SceneKind::GlyphRun(run) => run.origin,
            _ => item.bbox.center(),
        };
        let Some(node) = nodes.nearest(anchor.x, anchor.y) else {
            continue;
        };
        let file_id = match (
            tag_to_file.get(&node.input_tag),
            inputs.get(&node.input_tag),
        ) {
            (Some(&file_id), _) => file_id,
            // A `.toc` file or a package, which the project does not contain.
            (None, Some(path)) if !names_root_file(path, root_file, vfs) => continue,
            (None, _) => match root_file {
                Some(root) => root,
                None => continue,
            },
        };
        let span_id = spans.span_for_line_col(file_id, node.line, node.column, vfs)?;
        if !span_id.is_detached() {
            let occ = span_occurrences.entry(span_id).or_insert(0);
            item.span = span_id;
            item.id = ItemId::from_span(span_id, *occ);
            *occ = occ.saturating_add(1);
        }
    }
    Ok(())
}

/// Nodes of a sheet by height, to search only around a point.
struct NodesByHeight<'a> {
    nodes: &'a [SyncTexNode],
    /// Height and index of each node.
    sorted: Vec<(f64, usize)>,
}

impl<'a> NodesByHeight<'a> {
    fn new(nodes: &'a [SyncTexNode]) -> Self {
        let mut sorted: Vec<(f64, usize)> = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.v_pt, index))
            .collect();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        Self { nodes, sorted }
    }

    /// Finds the node closest to a point. Of nodes at practically the same distance, the most
    /// specific one counts, and then the first in the sheet.
    fn nearest(&self, x_pt: f64, y_pt: f64) -> Option<&'a SyncTexNode> {
        let split = self.sorted.partition_point(|&(v_pt, _)| v_pt < y_pt);
        let (above, below) = self.sorted.split_at(split);
        let mut near: Vec<(f64, usize)> = Vec::new();
        let mut min_dist2 = f64::INFINITY;
        let mut search = |&(v_pt, index): &(f64, usize)| {
            let dy2 = (v_pt - y_pt) * (v_pt - y_pt);
            if dy2 > min_dist2 + NEAR_DIST2 {
                return false;
            }
            if let Some(node) = self.nodes.get(index) {
                let dx = node.h_pt - x_pt;
                let dist2 = dx * dx + dy2;
                if dist2 <= min_dist2 + NEAR_DIST2 {
                    min_dist2 = min_dist2.min(dist2);
                    near.push((dist2, index));
                }
            }
            true
        };
        let _ = below.iter().all(&mut search);
        let _ = above.iter().rev().all(&mut search);

        near.retain(|&(dist2, _)| dist2 <= min_dist2 + NEAR_DIST2);
        near.sort_by_key(|&(_, index)| index);
        let mut best: Option<(&SyncTexNode, f64, u8)> = None;
        for (dist2, index) in near {
            let Some(node) = self.nodes.get(index) else {
                continue;
            };
            let prio = node_specificity(node.kind);
            let replace = match best {
                None => true,
                Some((_, best_dist2, best_prio)) => {
                    dist2 + SAME_DIST2 < best_dist2
                        || ((dist2 - best_dist2).abs() <= SAME_DIST2 && prio > best_prio)
                }
            };
            if replace {
                best = Some((node, dist2, prio));
            }
        }
        best.map(|(node, _, _)| node)
    }
}

/// Difference of squared distances that does not count.
const SAME_DIST2: f64 = 1e-6;
/// Nodes that are farther away than the closest one by this much are never chosen.
const NEAR_DIST2: f64 = 1e-5;

const fn node_specificity(kind: SyncTexNodeKind) -> u8 {
    match kind {
        SyncTexNodeKind::Current | SyncTexNodeKind::Math => 3,
        SyncTexNodeKind::Kern | SyncTexNodeKind::Glue => 2,
        SyncTexNodeKind::HBox | SyncTexNodeKind::VoidBox => 1,
        SyncTexNodeKind::VBox => 0,
    }
}

/// Whether `path` could be the root file under another directory.
fn names_root_file(path: &str, root_file: Option<FileId>, vfs: &Vfs) -> bool {
    let name = |path: &str| path.rsplit('/').next().map(str::to_owned);
    root_file
        .and_then(|root| vfs.path(root).ok().map(|root| name(root) == name(path)))
        .unwrap_or(true)
}

fn resolve_synctex_input_file(path: &str, root_file: Option<FileId>, vfs: &Vfs) -> Option<FileId> {
    if let Ok(Some(fid)) = vfs.file_id(path) {
        return Some(fid);
    }
    let trimmed = path.strip_prefix("./").unwrap_or(path);
    if let Ok(Some(fid)) = vfs.file_id(trimmed) {
        return Some(fid);
    }
    if let Some(root) = root_file
        && let Ok(root_path) = vfs.path(root)
        && (root_path == trimmed || root_path.ends_with(&format!("/{trimmed}")))
    {
        return Some(root);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks at every node, as a reference for the search by height.
    fn nearest_of_all(nodes: &[SyncTexNode], x_pt: f64, y_pt: f64) -> Option<&SyncTexNode> {
        let mut best: Option<(&SyncTexNode, f64, u8)> = None;
        for node in nodes {
            let (dx, dy) = (node.h_pt - x_pt, node.v_pt - y_pt);
            let dist2 = dx * dx + dy * dy;
            let prio = node_specificity(node.kind);
            if best.is_none_or(|(_, best_dist2, best_prio)| {
                dist2 + SAME_DIST2 < best_dist2
                    || ((dist2 - best_dist2).abs() <= SAME_DIST2 && prio > best_prio)
            }) {
                best = Some((node, dist2, prio));
            }
        }
        best.map(|(node, _, _)| node)
    }

    #[test]
    fn search_by_height_finds_the_same_node_as_a_full_scan() {
        const KINDS: [SyncTexNodeKind; 7] = [
            SyncTexNodeKind::VBox,
            SyncTexNodeKind::HBox,
            SyncTexNodeKind::VoidBox,
            SyncTexNodeKind::Kern,
            SyncTexNodeKind::Glue,
            SyncTexNodeKind::Math,
            SyncTexNodeKind::Current,
        ];
        let mut state = 7u32;
        let mut random = |bound: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (state >> 16) % bound
        };
        for _ in 0..200 {
            // Few distinct positions, some of them almost the same, so that ties are common.
            let nodes: Vec<SyncTexNode> = (0..60)
                .map(|line| SyncTexNode {
                    kind: KINDS[random(7) as usize],
                    line,
                    h_pt: f64::from(random(6)) * 10.0 + f64::from(random(4)) * 4e-4,
                    v_pt: f64::from(random(5)) * 12.0 + f64::from(random(4)) * 4e-4,
                    input_tag: 1,
                    column: 0,
                    width_pt: 0.0,
                    height_pt: 0.0,
                    depth_pt: 0.0,
                })
                .collect();
            let by_height = NodesByHeight::new(&nodes);
            for _ in 0..40 {
                let (x, y) = (f64::from(random(70)), f64::from(random(60)));
                assert_eq!(by_height.nearest(x, y), nearest_of_all(&nodes, x, y));
            }
        }
        assert_eq!(NodesByHeight::new(&[]).nearest(0.0, 0.0), None);
    }
}
