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

    let mut nodes = NodeTree::new(&sheet.nodes, MAX_SEARCH_STEPS);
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

/// Steps of the search for the nodes of one page, after which the remaining items stay without a
/// source position. Ordinary pages need less than a hundredth of it.
const MAX_SEARCH_STEPS: usize = 50_000_000;

/// Point of the page with a node.
struct NodePoint {
    position: [f64; 2],
    /// Index of the node in the sheet.
    index: usize,
    /// Coordinate that separates the points before this one in the tree from those after it.
    axis: usize,
}

/// Nodes of a sheet as a k-d tree: the middle point of a slice splits the rest in the direction in
/// which they are spread most. The nodes of a line of text differ in one direction only.
struct NodeTree<'a> {
    nodes: &'a [SyncTexNode],
    points: Vec<NodePoint>,
    /// Points that the search has looked at.
    steps: usize,
    max_steps: usize,
}

impl<'a> NodeTree<'a> {
    fn new(nodes: &'a [SyncTexNode], max_steps: usize) -> Self {
        let mut points: Vec<NodePoint> = Vec::with_capacity(nodes.len());
        let mut previous: Option<(&SyncTexNode, u8)> = None;
        for (index, node) in nodes.iter().enumerate() {
            let specificity = node_specificity(node.kind);
            // Whatever the search thinks of the node before, it never prefers one that directly
            // follows at the same place and is not more specific.
            if let Some((last, most)) = previous
                && last.h_pt.to_bits() == node.h_pt.to_bits()
                && last.v_pt.to_bits() == node.v_pt.to_bits()
                && most >= specificity
            {
                continue;
            }
            previous = Some((node, specificity));
            points.push(NodePoint {
                position: [node.h_pt, node.v_pt],
                index,
                axis: 0,
            });
        }
        split(&mut points);
        Self {
            nodes,
            points,
            steps: 0,
            max_steps,
        }
    }

    /// Finds the node closest to a point. Of nodes at practically the same distance, the most
    /// specific one counts, and then the first in the sheet.
    fn nearest(&mut self, x_pt: f64, y_pt: f64) -> Option<&'a SyncTexNode> {
        let mut search = Search {
            target: [x_pt, y_pt],
            min_dist2: f64::INFINITY,
            near: None,
            steps_left: self.max_steps.saturating_sub(self.steps),
        };
        let steps_before = search.steps_left;
        search.visit(&self.points);
        search.near = Some(Vec::new());
        search.visit(&self.points);
        self.steps += steps_before - search.steps_left;
        if search.steps_left == 0 {
            return None;
        }

        let mut near = search.near.unwrap_or_default();
        near.sort_unstable_by_key(|&(_, index)| index);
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

/// Orders `points` as a k-d tree.
fn split(points: &mut [NodePoint]) {
    if points.len() < 2 {
        return;
    }
    let extent = |axis: usize| {
        let positions = points.iter().map(|point| point.position[axis]);
        let ends = positions.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), at| {
            (low.min(at), high.max(at))
        });
        ends.1 - ends.0
    };
    let axis = usize::from(extent(1) > extent(0));
    let middle = points.len() / 2;
    points.select_nth_unstable_by(middle, |a, b| a.position[axis].total_cmp(&b.position[axis]));
    let (before, after) = points.split_at_mut(middle);
    after[0].axis = axis;
    split(before);
    split(&mut after[1..]);
}

/// Search for the smallest distance to a point and then, with `near`, for all nodes that have
/// practically that distance.
struct Search {
    target: [f64; 2],
    min_dist2: f64,
    near: Option<Vec<(f64, usize)>>,
    steps_left: usize,
}

impl Search {
    fn visit(&mut self, points: &[NodePoint]) {
        let Some(point) = points.get(points.len() / 2) else {
            return;
        };
        if self.steps_left == 0 {
            return;
        }
        self.steps_left -= 1;
        let [dx, dy] = [0, 1].map(|axis| point.position[axis] - self.target[axis]);
        let dist2 = dx * dx + dy * dy;
        match &mut self.near {
            None if dist2 < self.min_dist2 => self.min_dist2 = dist2,
            Some(near) if dist2 <= self.min_dist2 + NEAR_DIST2 => near.push((dist2, point.index)),
            _ => {}
        }

        let (before, after) = points.split_at(points.len() / 2);
        let after = &after[1..];
        let offset = point.position[point.axis] - self.target[point.axis];
        let (closer, farther) = if offset > 0.0 {
            (before, after)
        } else {
            (after, before)
        };
        self.visit(closer);
        let reach = match self.near {
            None => self.min_dist2,
            Some(_) => self.min_dist2 + NEAR_DIST2,
        };
        if offset * offset <= reach {
            self.visit(farther);
        }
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
    fn the_search_finds_the_same_node_as_a_full_scan() {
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
            let mut nodes: Vec<SyncTexNode> = (0..60)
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
            // Boxes and glue often start where the node before them did.
            for index in 1..nodes.len() {
                if random(2) == 0 {
                    let SyncTexNode { h_pt, v_pt, .. } = nodes[index - 1];
                    nodes[index] = SyncTexNode {
                        h_pt,
                        v_pt,
                        ..nodes[index].clone()
                    };
                }
            }
            let mut tree = NodeTree::new(&nodes, usize::MAX);
            for _ in 0..40 {
                let (x, y) = (f64::from(random(70)), f64::from(random(60)));
                assert_eq!(tree.nearest(x, y), nearest_of_all(&nodes, x, y));
            }
        }
        assert_eq!(NodeTree::new(&[], usize::MAX).nearest(0.0, 0.0), None);
    }
    fn glue(count: u32, h_pt: impl Fn(u32) -> f64) -> Vec<SyncTexNode> {
        let node = |line| SyncTexNode {
            kind: SyncTexNodeKind::Glue,
            line,
            h_pt: h_pt(line),
            v_pt: 100.0,
            input_tag: 1,
            column: 0,
            width_pt: 0.0,
            height_pt: 0.0,
            depth_pt: 0.0,
        };
        (0..count).map(node).collect()
    }

    #[test]
    fn many_nodes_at_one_height_take_few_steps() {
        let nodes = glue(100_000, |line| f64::from(line) * 0.015);
        let mut tree = NodeTree::new(&nodes, MAX_SEARCH_STEPS);
        for line in 0..100_000 {
            let found = tree.nearest(f64::from(line) * 0.015, 100.0);
            assert_eq!(found.map(|node| node.line), Some(line));
        }
        assert!(tree.steps < 100_000 * 100, "{} steps", tree.steps);
    }

    #[test]
    fn a_hopeless_search_ends() {
        // All nodes have the same distance from the middle, so each search looks at all of them.
        let mut nodes = glue(1000, |_| 0.0);
        for (index, node) in (0u32..).zip(&mut nodes) {
            let angle = f64::from(index) * 0.01;
            (node.h_pt, node.v_pt) = (10.0 * angle.cos(), 10.0 * angle.sin());
        }
        let mut tree = NodeTree::new(&nodes, 10_000);
        assert!(tree.nearest(0.0, 0.0).is_some());
        assert!((0..100).any(|_| tree.nearest(0.0, 0.0).is_none()));
        assert!(tree.steps <= 10_000);
    }
}
