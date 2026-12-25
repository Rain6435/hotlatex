use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use hlx_vfs::FileId;
use serde::{Deserialize, Serialize};

use crate::error::SpanError;
use crate::line_index::LineIndex;
use crate::span_id::{ByteRange, SourceLocation, SpanId};

/// Input tree node used when indexing or replacing subtrees in a [`SpanTable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanNodeInput {
    /// Source byte range spanned by this node.
    pub range: ByteRange,
    /// Ordered child nodes enclosed by this node.
    pub children: Vec<SpanNodeInput>,
}

impl SpanNodeInput {
    /// Creates a leaf node with no children.
    #[must_use]
    pub fn leaf(range: ByteRange) -> Self {
        Self {
            range,
            children: Vec::new(),
        }
    }

    /// Creates a branch node with the given ordered children.
    #[must_use]
    pub fn branch(range: ByteRange, children: Vec<SpanNodeInput>) -> Self {
        Self { range, children }
    }
}

/// Entry stored in a [`SpanTable`] in pre-order traversal and ascending [`SpanId`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanEntry {
    /// Stable hierarchical identifier for this node.
    pub span_id: SpanId,
    /// Current resolved byte range of this node in the file.
    pub range: ByteRange,
    /// Enclosing parent span, if this is not a top-level node.
    pub parent: Option<SpanId>,
    /// Nesting depth (`0` for top-level nodes).
    pub depth: u16,
}

/// Result returned after allocating, replacing, or inserting nodes in a [`SpanTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReallocationResult {
    /// Newly allocated [`SpanId`]s in pre-order traversal order.
    pub allocated: Vec<SpanId>,
    /// Existing nodes whose [`SpanId`]s changed due to local gap exhaustion re-spacing.
    ///
    /// Empty in the common case when the local gap accommodated all new nodes.
    pub remapped: Vec<(SpanId, SpanId)>,
    /// `true` if a local re-spacing fallback was triggered to resolve gap exhaustion.
    pub respaced: bool,
}

#[derive(Debug, Clone)]
struct SpanTableInner {
    file_id: FileId,
    entries: Vec<SpanEntry>,
}

struct FlatNode {
    range: ByteRange,
    parent_flat_idx: Option<usize>,
    external_parent: Option<SpanId>,
    depth: u16,
}

/// Per-file hierarchical mapping between stable [`SpanId`]s and resolved [`ByteRange`]s.
///
/// Cloning (or calling [`Self::snapshot`]) is an `O(1)` copy-on-write `Arc` clone so background
/// threads can safely read revision `R` while foreground edits update revision `R + 1`.
#[derive(Debug, Clone)]
pub struct SpanTable {
    inner: Arc<SpanTableInner>,
}

impl SpanTable {
    /// Creates an empty [`SpanTable`] for `file_id`.
    pub fn new(file_id: FileId) -> Result<Self, SpanError> {
        validate_file_id(file_id)?;
        Ok(Self {
            inner: Arc::new(SpanTableInner {
                file_id,
                entries: Vec::new(),
            }),
        })
    }

    /// Builds a [`SpanTable`] from flat top-level byte ranges with evenly distributed IDs.
    pub fn from_ranges(file_id: FileId, ranges: &[ByteRange]) -> Result<Self, SpanError> {
        let nodes: Vec<SpanNodeInput> = ranges.iter().copied().map(SpanNodeInput::leaf).collect();
        Self::from_tree(file_id, &nodes)
    }

    /// Builds a [`SpanTable`] from a forest of syntax nodes in pre-order traversal order.
    pub fn from_tree(file_id: FileId, roots: &[SpanNodeInput]) -> Result<Self, SpanError> {
        validate_file_id(file_id)?;
        let mut flat = Vec::new();
        for root in roots {
            flatten_node(root, None, 0, &mut flat)?;
        }

        let high = u128::from(SpanId::MAX_NODE_NUMBER) + 1;
        let ids = distribute_node_numbers(0, high, flat.len())?;
        let entries = materialize_flat_nodes(file_id, &flat, &ids)?;

        Ok(Self {
            inner: Arc::new(SpanTableInner { file_id, entries }),
        })
    }

    /// Returns a cheaply cloneable immutable snapshot of this table.
    #[must_use]
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    /// Returns the [`FileId`] owned by this table.
    #[must_use]
    pub fn file_id(&self) -> FileId {
        self.inner.file_id
    }

    /// Returns the number of entries in this table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.entries.len()
    }

    /// Returns `true` if this table contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.entries.is_empty()
    }

    /// Returns all entries in pre-order and strictly ascending [`SpanId`] order.
    #[must_use]
    pub fn entries(&self) -> &[SpanEntry] {
        &self.inner.entries
    }

    /// Looks up the full [`SpanEntry`] for `span_id` in `O(log N)` time.
    #[must_use]
    pub fn get(&self, span_id: SpanId) -> Option<&SpanEntry> {
        let idx = self.find_index(span_id)?;
        self.inner.entries.get(idx)
    }

    /// Returns the resolved [`ByteRange`] for `span_id`, if present.
    #[must_use]
    pub fn range(&self, span_id: SpanId) -> Option<ByteRange> {
        self.get(span_id).map(|e| e.range)
    }

    /// Returns the immediate parent [`SpanId`] of `span_id`, if present and non-root.
    #[must_use]
    pub fn parent(&self, span_id: SpanId) -> Option<SpanId> {
        self.get(span_id).and_then(|e| e.parent)
    }

    /// Returns the chain of enclosing ancestors from immediate parent up to the root.
    pub fn ancestors(&self, span_id: SpanId) -> Result<Vec<SpanId>, SpanError> {
        let Some(entry) = self.get(span_id) else {
            return Err(SpanError::UnknownSpanId { span_id });
        };
        let mut chain = Vec::new();
        let mut cursor = entry.parent;
        while let Some(parent_id) = cursor {
            chain.push(parent_id);
            cursor = self.get(parent_id).and_then(|e| e.parent);
        }
        Ok(chain)
    }

    /// Finds the deepest (and narrowest) span enclosing `byte_offset`.
    #[must_use]
    pub fn enclosing_span(&self, byte_offset: usize) -> Option<SpanId> {
        let mut best: Option<&SpanEntry> = None;
        for entry in &self.inner.entries {
            let matches = if entry.range.is_empty() {
                entry.range.start == byte_offset
            } else {
                entry.range.contains_offset(byte_offset)
            };
            if !matches {
                continue;
            }
            let replace = match best {
                None => true,
                Some(prev) => {
                    entry.depth > prev.depth
                        || (entry.depth == prev.depth && entry.range.len() < prev.range.len())
                }
            };
            if replace {
                best = Some(entry);
            }
        }
        best.map(|e| e.span_id)
    }

    /// Returns all [`SpanId`]s whose byte ranges overlap `range`.
    #[must_use]
    pub fn spans_overlapping(&self, range: Range<usize>) -> Vec<SpanId> {
        self.inner
            .entries
            .iter()
            .filter(|entry| {
                if entry.range.is_empty() {
                    range.start <= entry.range.start && entry.range.start < range.end
                } else {
                    entry.range.start < range.end && range.start < entry.range.end
                }
            })
            .map(|entry| entry.span_id)
            .collect()
    }

    /// Returns the immediately preceding and following [`SpanId`]s in pre-order sequence.
    #[must_use]
    pub fn nearest_neighbors(&self, span_id: SpanId) -> Option<(Option<SpanId>, Option<SpanId>)> {
        let idx = self.find_index(span_id)?;
        let prev = idx
            .checked_sub(1)
            .and_then(|i| self.inner.entries.get(i))
            .map(|e| e.span_id);
        let next = self.inner.entries.get(idx + 1).map(|e| e.span_id);
        Some((prev, next))
    }

    /// Resolves `span_id`'s start byte offset into a full [`SourceLocation`] via `line_index`.
    pub fn resolve_location(
        &self,
        span_id: SpanId,
        line_index: &LineIndex,
    ) -> Result<SourceLocation, SpanError> {
        let Some(entry) = self.get(span_id) else {
            return Err(SpanError::UnknownSpanId { span_id });
        };
        line_index.source_location(self.inner.file_id, entry.range.start)
    }

    /// Shifts byte ranges for an edit occurring at `from_offset` with signed `byte_delta`.
    ///
    /// Entries starting at or after `from_offset` shift both bounds; entries strictly spanning
    /// `from_offset` shift only `end`.
    pub fn shift_ranges(&mut self, from_offset: usize, byte_delta: isize) -> Result<(), SpanError> {
        if byte_delta == 0 {
            return Ok(());
        }

        let mut updated = Vec::with_capacity(self.inner.entries.len());
        for entry in &self.inner.entries {
            let mut next = *entry;
            if entry.range.start >= from_offset {
                let start = shift_offset(entry.range.start, byte_delta)?;
                let end = shift_offset(entry.range.end, byte_delta)?;
                next.range = ByteRange::new(start, end)?;
            } else if entry.range.end >= from_offset {
                let end = shift_offset(entry.range.end, byte_delta)?;
                next.range = ByteRange::new(entry.range.start, end)?;
            }
            updated.push(next);
        }

        Arc::make_mut(&mut self.inner).entries = updated;
        Ok(())
    }

    /// Replaces `target`'s entire subtree with `replacement`, applying `byte_delta` to enclosing
    /// ancestors and all subsequent sibling/following nodes.
    ///
    /// Unchanged nodes retain their exact [`SpanId`]s whenever the numeric gap between `target`'s
    /// adjacent unchanged entries can accommodate the replacement subtree. Only if that gap is
    /// exhausted does this method perform minimal local re-spacing.
    pub fn replace_subtree(
        &mut self,
        target: SpanId,
        replacement: SpanNodeInput,
        edit_range: Range<usize>,
        byte_delta: isize,
    ) -> Result<ReallocationResult, SpanError> {
        if edit_range.start > edit_range.end {
            return Err(SpanError::InvalidByteRange {
                start: edit_range.start,
                end: edit_range.end,
                reason: "edit start exceeds end",
            });
        }

        let Some(replace_start) = self.find_index(target) else {
            return Err(SpanError::UnknownSpanId { span_id: target });
        };
        let replace_end = self.subtree_end(replace_start);
        let target_entry = self.inner.entries[replace_start];

        let mut flat = Vec::new();
        flatten_node(
            &replacement,
            target_entry.parent,
            target_entry.depth,
            &mut flat,
        )?;

        // Collect enclosing ancestor IDs so we only expand their end offsets.
        let ancestor_ids = self.ancestors(target)?;
        let mut shifted_entries = self.inner.entries.clone();
        if byte_delta != 0 {
            for entry in shifted_entries.iter_mut().take(replace_start) {
                if ancestor_ids.contains(&entry.span_id) && entry.range.end >= edit_range.end {
                    let end = shift_offset(entry.range.end, byte_delta)?;
                    entry.range = ByteRange::new(entry.range.start, end)?;
                }
            }
            for entry in shifted_entries.iter_mut().skip(replace_end) {
                let start = shift_offset(entry.range.start, byte_delta)?;
                let end = shift_offset(entry.range.end, byte_delta)?;
                entry.range = ByteRange::new(start, end)?;
            }
        }

        let file_id = self.inner.file_id;
        let result = allocate_and_splice(
            file_id,
            &mut shifted_entries,
            replace_start,
            replace_end,
            &flat,
        )?;
        Arc::make_mut(&mut self.inner).entries = shifted_entries;
        Ok(result)
    }

    /// Inserts `nodes` strictly between optional `left` and `right` anchor [`SpanId`]s.
    ///
    /// If the numeric gap between the insertion neighbors is exhausted, minimal local re-spacing
    /// preserves strict monotonic ordering across the entire table.
    pub fn insert_between(
        &mut self,
        left: Option<SpanId>,
        right: Option<SpanId>,
        nodes: &[SpanNodeInput],
        parent: Option<SpanId>,
    ) -> Result<ReallocationResult, SpanError> {
        let left_idx = match left {
            Some(id) => Some(
                self.find_index(id)
                    .ok_or(SpanError::UnknownSpanId { span_id: id })?,
            ),
            None => None,
        };
        let right_idx = match right {
            Some(id) => Some(
                self.find_index(id)
                    .ok_or(SpanError::UnknownSpanId { span_id: id })?,
            ),
            None => None,
        };

        if let (Some(l_idx), Some(r_idx)) = (left_idx, right_idx)
            && l_idx >= r_idx
        {
            return Err(SpanError::InvalidSpanOrder {
                left: self.inner.entries[l_idx].span_id,
                right: self.inner.entries[r_idx].span_id,
            });
        }

        let depth = match parent {
            Some(p_id) => {
                let p_entry = self
                    .get(p_id)
                    .ok_or(SpanError::UnknownSpanId { span_id: p_id })?;
                p_entry
                    .depth
                    .checked_add(1)
                    .ok_or(SpanError::NumericOverflow {
                        reason: "span tree depth exceeds u16::MAX",
                    })?
            }
            None => 0,
        };

        let insert_pos = match (left_idx, right_idx) {
            (Some(l_idx), _) => l_idx + 1,
            (None, Some(_)) => 0,
            (None, None) => self.inner.entries.len(),
        };

        let mut flat = Vec::new();
        for node in nodes {
            flatten_node(node, parent, depth, &mut flat)?;
        }

        let mut working = self.inner.entries.clone();
        let file_id = self.inner.file_id;
        let result = allocate_and_splice(file_id, &mut working, insert_pos, insert_pos, &flat)?;
        Arc::make_mut(&mut self.inner).entries = working;
        Ok(result)
    }

    /// Inserts `node` immediately after `after`'s entire subtree (or at the start if `None`).
    pub fn insert_after(
        &mut self,
        after: Option<SpanId>,
        node: SpanNodeInput,
        parent: Option<SpanId>,
    ) -> Result<ReallocationResult, SpanError> {
        let insert_pos = match after {
            Some(id) => {
                let idx = self
                    .find_index(id)
                    .ok_or(SpanError::UnknownSpanId { span_id: id })?;
                self.subtree_end(idx)
            }
            None => 0,
        };

        let depth = match parent {
            Some(p_id) => {
                let p_entry = self
                    .get(p_id)
                    .ok_or(SpanError::UnknownSpanId { span_id: p_id })?;
                p_entry
                    .depth
                    .checked_add(1)
                    .ok_or(SpanError::NumericOverflow {
                        reason: "span tree depth exceeds u16::MAX",
                    })?
            }
            None => 0,
        };

        let mut flat = Vec::new();
        flatten_node(&node, parent, depth, &mut flat)?;

        let mut working = self.inner.entries.clone();
        let file_id = self.inner.file_id;
        let result = allocate_and_splice(file_id, &mut working, insert_pos, insert_pos, &flat)?;
        Arc::make_mut(&mut self.inner).entries = working;
        Ok(result)
    }

    /// Removes `target` and all of its descendants, returning their removed [`SpanId`]s.
    pub fn remove_subtree(&mut self, target: SpanId) -> Result<Vec<SpanId>, SpanError> {
        let Some(start) = self.find_index(target) else {
            return Err(SpanError::UnknownSpanId { span_id: target });
        };
        let end = self.subtree_end(start);
        let removed = Arc::make_mut(&mut self.inner)
            .entries
            .drain(start..end)
            .map(|e| e.span_id)
            .collect();
        Ok(removed)
    }

    fn find_index(&self, span_id: SpanId) -> Option<usize> {
        if span_id.is_detached() || span_id.file_id() != Some(self.inner.file_id) {
            return None;
        }
        self.inner
            .entries
            .binary_search_by_key(&span_id, |entry| entry.span_id)
            .ok()
    }

    fn subtree_end(&self, start_idx: usize) -> usize {
        let base_depth = self.inner.entries[start_idx].depth;
        let mut idx = start_idx + 1;
        while idx < self.inner.entries.len() && self.inner.entries[idx].depth > base_depth {
            idx += 1;
        }
        idx
    }
}

fn validate_file_id(file_id: FileId) -> Result<(), SpanError> {
    if file_id.as_u32() > SpanId::MAX_FILE_ID {
        return Err(SpanError::FileIdOutOfRange { file_id });
    }
    Ok(())
}

fn shift_offset(offset: usize, delta: isize) -> Result<usize, SpanError> {
    let shifted = (offset as i128) + (delta as i128);
    if shifted < 0 {
        return Err(SpanError::ByteOffsetOverflow { offset, delta });
    }
    usize::try_from(shifted).map_err(|_| SpanError::ByteOffsetOverflow { offset, delta })
}

fn flatten_node(
    node: &SpanNodeInput,
    parent: Option<SpanId>,
    depth: u16,
    out: &mut Vec<FlatNode>,
) -> Result<(), SpanError> {
    let idx = out.len();
    out.push(FlatNode {
        range: node.range,
        parent_flat_idx: None,
        external_parent: parent,
        depth,
    });

    if !node.children.is_empty() {
        let child_depth = depth.checked_add(1).ok_or(SpanError::NumericOverflow {
            reason: "span tree depth exceeds u16::MAX",
        })?;
        for child in &node.children {
            let child_start = out.len();
            flatten_node(child, None, child_depth, out)?;
            out[child_start].parent_flat_idx = Some(idx);
        }
    }
    Ok(())
}

fn materialize_flat_nodes(
    file_id: FileId,
    flat: &[FlatNode],
    node_numbers: &[u64],
) -> Result<Vec<SpanEntry>, SpanError> {
    let mut ids = Vec::with_capacity(flat.len());
    for &num in node_numbers {
        ids.push(SpanId::new(file_id, num)?);
    }

    let mut entries = Vec::with_capacity(flat.len());
    for (i, node) in flat.iter().enumerate() {
        let parent = match node.parent_flat_idx {
            Some(p_idx) => Some(ids[p_idx]),
            None => node.external_parent,
        };
        entries.push(SpanEntry {
            span_id: ids[i],
            range: node.range,
            parent,
            depth: node.depth,
        });
    }
    Ok(entries)
}

fn distribute_node_numbers(low: u128, high: u128, count: usize) -> Result<Vec<u64>, SpanError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let available = high.saturating_sub(low).saturating_sub(1);
    if available < count as u128 {
        return Err(SpanError::SpanSpaceExhausted { required: count });
    }
    let span = high - low;
    let denom = (count as u128) + 1;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let num = low + (span * (i as u128 + 1)) / denom;
        let val = u64::try_from(num).map_err(|_| SpanError::NumericOverflow {
            reason: "allocated node number exceeds u64",
        })?;
        out.push(val);
    }
    Ok(out)
}

fn bounds_for_window(entries: &[SpanEntry], win_start: usize, win_end: usize) -> (u128, u128) {
    let low = if win_start > 0 {
        u128::from(entries[win_start - 1].span_id.node_number())
    } else {
        0
    };
    let high = if win_end < entries.len() {
        u128::from(entries[win_end].span_id.node_number())
    } else {
        u128::from(SpanId::MAX_NODE_NUMBER) + 1
    };
    (low, high)
}

fn find_enclosing_ancestor_window(
    entries: &[SpanEntry],
    replace_start: usize,
    replace_end: usize,
    insert_count: usize,
) -> Option<(usize, usize)> {
    let mut cursor_parent = if replace_start < entries.len() && replace_end > replace_start {
        entries[replace_start].parent
    } else if replace_start > 0 {
        // When inserting directly, look at the preceding entry's parent chain.
        entries[replace_start - 1].parent
    } else {
        None
    };

    while let Some(anc_id) = cursor_parent {
        let anc_idx = entries.binary_search_by_key(&anc_id, |e| e.span_id).ok()?;
        let anc_depth = entries[anc_idx].depth;
        let mut anc_end = anc_idx + 1;
        while anc_end < entries.len() && entries[anc_end].depth > anc_depth {
            anc_end += 1;
        }

        let win_start = anc_idx + 1;
        let win_end = anc_end;
        if win_start <= replace_start && replace_end <= win_end {
            let total = (replace_start - win_start) + insert_count + (win_end - replace_end);
            let (low, high) = bounds_for_window(entries, win_start, win_end);
            let available = high.saturating_sub(low).saturating_sub(1);
            if available >= total as u128 {
                return Some((win_start, win_end));
            }
        }
        cursor_parent = entries[anc_idx].parent;
    }

    None
}

fn find_minimal_window(
    entries: &[SpanEntry],
    replace_start: usize,
    replace_end: usize,
    insert_count: usize,
) -> Option<(usize, usize)> {
    if let Some(anc_win) =
        find_enclosing_ancestor_window(entries, replace_start, replace_end, insert_count)
    {
        return Some(anc_win);
    }

    let len = entries.len();
    let mut radius: usize = 1;
    loop {
        let win_start = replace_start.saturating_sub(radius);
        let win_end = replace_end.saturating_add(radius).min(len);
        let total = (replace_start - win_start) + insert_count + (win_end - replace_end);
        let (low, high) = bounds_for_window(entries, win_start, win_end);
        let available = high.saturating_sub(low).saturating_sub(1);

        let is_full = win_start == 0 && win_end == len;
        let has_headroom = available >= (total as u128).saturating_mul(4);
        if (is_full && available >= total as u128) || has_headroom {
            return Some((win_start, win_end));
        }

        if is_full {
            return None;
        }
        radius = radius.saturating_mul(2);
    }
}

fn allocate_and_splice(
    file_id: FileId,
    entries: &mut Vec<SpanEntry>,
    replace_start: usize,
    replace_end: usize,
    flat: &[FlatNode],
) -> Result<ReallocationResult, SpanError> {
    if flat.is_empty() {
        entries.drain(replace_start..replace_end);
        return Ok(ReallocationResult {
            allocated: Vec::new(),
            remapped: Vec::new(),
            respaced: false,
        });
    }

    let (low, high) = bounds_for_window(entries, replace_start, replace_end);
    let available = high.saturating_sub(low).saturating_sub(1);

    // Fast path: allocate strictly within the existing gap without touching any neighbor ID.
    if available >= flat.len() as u128 {
        let node_nums = distribute_node_numbers(low, high, flat.len())?;
        let new_entries = materialize_flat_nodes(file_id, flat, &node_nums)?;
        let allocated: Vec<SpanId> = new_entries.iter().map(|e| e.span_id).collect();
        entries.splice(replace_start..replace_end, new_entries);
        return Ok(ReallocationResult {
            allocated,
            remapped: Vec::new(),
            respaced: false,
        });
    }

    // Slow path: local gap exhausted — re-space the smallest enclosing window.
    let prefix_after = replace_start;
    let suffix_start = replace_end;
    let total_needed = entries.len() - (suffix_start - prefix_after) + flat.len();
    let Some((win_start, win_end)) =
        find_minimal_window(entries, replace_start, replace_end, flat.len())
    else {
        return Err(SpanError::SpanSpaceExhausted {
            required: total_needed,
        });
    };

    let (win_low, win_high) = bounds_for_window(entries, win_start, win_end);
    let prefix_len = replace_start - win_start;
    let suffix_len = win_end - replace_end;
    let total_in_window = prefix_len + flat.len() + suffix_len;

    let node_nums = distribute_node_numbers(win_low, win_high, total_in_window)?;
    let mid_nums = &node_nums[prefix_len..prefix_len + flat.len()];
    let new_mid_entries = materialize_flat_nodes(file_id, flat, mid_nums)?;
    let allocated: Vec<SpanId> = new_mid_entries.iter().map(|e| e.span_id).collect();

    let mut remapped = Vec::new();
    let mut remap_map: BTreeMap<SpanId, SpanId> = BTreeMap::new();
    let mut replacement_window = Vec::with_capacity(total_in_window);

    for (offset, existing) in entries[win_start..replace_start].iter().enumerate() {
        let new_id = SpanId::new(file_id, node_nums[offset])?;
        if new_id != existing.span_id {
            remapped.push((existing.span_id, new_id));
            remap_map.insert(existing.span_id, new_id);
        }
        let mut updated = *existing;
        updated.span_id = new_id;
        replacement_window.push(updated);
    }

    replacement_window.extend(new_mid_entries);

    let suffix_num_start = prefix_len + flat.len();
    for (offset, existing) in entries[replace_end..win_end].iter().enumerate() {
        let new_id = SpanId::new(file_id, node_nums[suffix_num_start + offset])?;
        if new_id != existing.span_id {
            remapped.push((existing.span_id, new_id));
            remap_map.insert(existing.span_id, new_id);
        }
        let mut updated = *existing;
        updated.span_id = new_id;
        replacement_window.push(updated);
    }

    entries.splice(win_start..win_end, replacement_window);

    if !remap_map.is_empty() {
        for entry in entries.iter_mut() {
            if let Some(parent_id) = entry.parent
                && let Some(&new_parent_id) = remap_map.get(&parent_id)
            {
                entry.parent = Some(new_parent_id);
            }
        }
    }

    Ok(ReallocationResult {
        allocated,
        remapped,
        respaced: true,
    })
}
