use std::collections::BTreeSet;

use pdf_writer::Ref;

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;

/// Default minimum child count for non-root `/Pages` branch nodes.
pub const DEFAULT_MIN_CHILDREN: usize = 4;

/// Default maximum child count for any `/Pages` branch node.
pub const DEFAULT_MAX_CHILDREN: usize = 16;

/// Hard safety ceiling on page tree depth to guard against malformed trees or cycles.
pub const MAX_TREE_DEPTH: usize = 64;

/// Configurable B-tree branching factor for [`BalancedPageTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchingFactor {
    /// Minimum number of children allowed on non-root [`PagesBranch`] nodes (`>= 2`).
    pub min_children: usize,
    /// Maximum number of children allowed on any [`PagesBranch`] node (`>= 2 * min_children`).
    pub max_children: usize,
}

impl Default for BranchingFactor {
    fn default() -> Self {
        Self {
            min_children: DEFAULT_MIN_CHILDREN,
            max_children: DEFAULT_MAX_CHILDREN,
        }
    }
}

impl BranchingFactor {
    /// Constructs a validated [`BranchingFactor`].
    pub fn new(min_children: usize, max_children: usize) -> Result<Self, PdfError> {
        if min_children < 2 || max_children < min_children.saturating_mul(2) {
            return Err(PdfError::InvalidBranchingFactor {
                min_children,
                max_children,
            });
        }
        Ok(Self {
            min_children,
            max_children,
        })
    }

    /// Target fill count used when constructing balanced trees bottom-up.
    #[must_use]
    pub const fn target_fill(&self) -> usize {
        self.min_children + (self.max_children - self.min_children) / 2
    }
}

/// Intermediate `/Pages` dictionary node in the balanced PDF page tree (ISO 32000-2 §7.7.3).
///
/// Inheritable attributes such as `/Resources` and `/MediaBox` are intentionally **never**
/// stored on branch nodes so single-page incremental updates remain self-contained (§7.7.3.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagesBranch {
    /// Indirect object reference for this `/Pages` dictionary.
    pub obj_ref: Ref,
    /// Parent `/Pages` reference (`None` strictly for the root node).
    pub parent: Option<Ref>,
    /// Ordered child nodes (`/Kids`).
    pub children: Vec<PageTreeNode>,
    /// Exact total number of descendant leaf pages (`/Count`).
    pub total_page_count: u32,
    /// `true` if this `/Pages` dictionary must be emitted in the next incremental revision.
    pub dirty: bool,
}

impl PagesBranch {
    /// Returns the ordered indirect object references for this branch's `/Kids` array.
    #[must_use]
    pub fn child_refs(&self) -> Vec<Ref> {
        self.children.iter().map(PageTreeNode::obj_ref).collect()
    }
}

/// Leaf `/Page` dictionary node in the balanced PDF page tree (ISO 32000-2 §7.7.3.3).
///
/// Leaf `/Page` objects own their own `/Resources` and `/MediaBox` dictionaries so replacing
/// page content never requires rewriting ancestor `/Pages` nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLeaf {
    /// Indirect object reference for this `/Page` dictionary.
    pub obj_ref: Ref,
    /// Indirect object reference for this page's content stream.
    pub content_ref: Ref,
    /// Indirect object reference of the enclosing `/Pages` parent branch.
    pub parent: Ref,
    /// 0-based page index in document order (in-memory only; not stored in the PDF `/Page` dict).
    pub page_index: u32,
    /// `true` if this `/Page` dictionary must be emitted in the next incremental revision.
    pub dirty: bool,
}

/// Either an intermediate [`PagesBranch`] or a leaf [`PageLeaf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageTreeNode {
    /// Intermediate `/Pages` node.
    Branch(PagesBranch),
    /// Leaf `/Page` node.
    Leaf(PageLeaf),
}

impl PageTreeNode {
    /// Returns this node's indirect object reference.
    #[must_use]
    pub const fn obj_ref(&self) -> Ref {
        match self {
            Self::Branch(branch) => branch.obj_ref,
            Self::Leaf(leaf) => leaf.obj_ref,
        }
    }

    /// Returns the number of leaf pages represented by this subtree.
    #[must_use]
    pub const fn page_count(&self) -> u32 {
        match self {
            Self::Branch(branch) => branch.total_page_count,
            Self::Leaf(_) => 1,
        }
    }

    /// Returns `true` if this node is marked dirty for the next incremental revision.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        match self {
            Self::Branch(branch) => branch.dirty,
            Self::Leaf(leaf) => leaf.dirty,
        }
    }

    /// Returns this node's parent `/Pages` reference (`None` only for the root branch).
    #[must_use]
    pub const fn parent(&self) -> Option<Ref> {
        match self {
            Self::Branch(branch) => branch.parent,
            Self::Leaf(leaf) => Some(leaf.parent),
        }
    }

    fn set_parent(&mut self, parent: Ref) {
        match self {
            Self::Branch(branch) => branch.parent = Some(parent),
            Self::Leaf(leaf) => leaf.parent = parent,
        }
    }

    fn mark_dirty(&mut self, dirty_out: &mut BTreeSet<Ref>) {
        match self {
            Self::Branch(branch) => {
                branch.dirty = true;
                dirty_out.insert(branch.obj_ref);
            }
            Self::Leaf(leaf) => {
                leaf.dirty = true;
                dirty_out.insert(leaf.obj_ref);
            }
        }
    }

    /// Shifts every leaf's in-memory `page_index` by `delta` without marking nodes dirty.
    fn shift_page_indices(&mut self, delta: i64) {
        match self {
            Self::Leaf(leaf) => {
                let updated = i64::from(leaf.page_index) + delta;
                leaf.page_index = updated.clamp(0, i64::from(u32::MAX)) as u32;
            }
            Self::Branch(branch) => {
                for child in &mut branch.children {
                    child.shift_page_indices(delta);
                }
            }
        }
    }

    fn clear_dirty(&mut self) {
        match self {
            Self::Branch(branch) => {
                branch.dirty = false;
                for child in &mut branch.children {
                    child.clear_dirty();
                }
            }
            Self::Leaf(leaf) => {
                leaf.dirty = false;
            }
        }
    }
}

/// Summary of nodes requiring re-emission after a page tree operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeUpdate {
    /// Deterministic list of indirect object references marked dirty by the operation.
    pub dirty_nodes: Vec<Ref>,
    /// `true` if the root `/Pages` reference changed and the `/Catalog` must be rewritten.
    pub root_changed: bool,
    /// Current root `/Pages` indirect object reference.
    pub root_ref: Ref,
}

/// Outcome of inserting a new page into [`BalancedPageTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageInsertResult {
    /// Snapshot of the newly created leaf `/Page` node.
    pub leaf: PageLeaf,
    /// Minimal set of dirty nodes to emit in the next incremental revision.
    pub update: TreeUpdate,
}

/// Outcome of removing a page from [`BalancedPageTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRemoveResult {
    /// Leaf `/Page` node that was removed from the tree.
    pub removed_leaf: PageLeaf,
    /// Minimal set of dirty nodes to emit in the next incremental revision.
    pub update: TreeUpdate,
}

/// Balanced B-tree manager for PDF `/Pages` and `/Page` nodes (ISO 32000-2 §7.7.3).
///
/// Guarantees `O(log N)` dirty objects on page insertion/deletion and **exactly 1** dirty `/Page`
/// node (0 ancestor `/Pages` nodes) when replacing page content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalancedPageTree {
    root: PagesBranch,
    factor: BranchingFactor,
    root_changed: bool,
}

impl BalancedPageTree {
    /// Builds a balanced page tree bottom-up with the default branching factor (`4..=16`).
    ///
    /// Returns [`PdfError::EmptyDocument`] when `page_count == 0`.
    pub fn build_initial(page_count: usize, alloc: &mut ObjIdAllocator) -> Result<Self, PdfError> {
        Self::build_initial_with_factor(page_count, BranchingFactor::default(), alloc)
    }

    /// Builds a balanced page tree bottom-up, emitting a single blank placeholder page when
    /// `page_count == 0` so the resulting tree always satisfies ISO 32000-2 §7.7.3.
    pub fn build_initial_or_blank(
        page_count: usize,
        alloc: &mut ObjIdAllocator,
    ) -> Result<Self, PdfError> {
        let count = if page_count == 0 { 1 } else { page_count };
        Self::build_initial_with_factor(count, BranchingFactor::default(), alloc)
    }

    /// Builds a balanced page tree bottom-up with an explicit [`BranchingFactor`].
    pub fn build_initial_with_factor(
        page_count: usize,
        factor: BranchingFactor,
        alloc: &mut ObjIdAllocator,
    ) -> Result<Self, PdfError> {
        if page_count == 0 {
            return Err(PdfError::EmptyDocument);
        }
        if u32::try_from(page_count).is_err() {
            return Err(PdfError::PageCountOverflow);
        }

        // Pre-compute required branch nodes so allocator exhaustion fails atomically.
        let group_plan = plan_initial_groups(page_count, factor)?;
        if group_plan.len() > MAX_TREE_DEPTH {
            return Err(PdfError::TreeInvariantViolation {
                reason: format!(
                    "initial tree depth {} exceeds MAX_TREE_DEPTH ({MAX_TREE_DEPTH})",
                    group_plan.len()
                ),
            });
        }
        let branch_count: usize = group_plan.iter().map(Vec::len).sum();
        let total_refs = page_count
            .checked_mul(2)
            .and_then(|n| n.checked_add(branch_count))
            .ok_or(PdfError::ObjectIdExhausted)?;
        if alloc.remaining() < total_refs {
            return Err(PdfError::ObjectIdExhausted);
        }

        // Create leaf nodes with placeholder parent; each parent overwrites it below.
        let mut current_level: Vec<PageTreeNode> = Vec::with_capacity(page_count);
        for idx in 0..page_count {
            let obj_ref = alloc.alloc()?;
            let content_ref = alloc.alloc()?;
            current_level.push(PageTreeNode::Leaf(PageLeaf {
                obj_ref,
                content_ref,
                parent: obj_ref,
                page_index: idx as u32,
                dirty: true,
            }));
        }

        // Build internal branch levels bottom-up.
        for sizes in group_plan {
            let mut next_level = Vec::with_capacity(sizes.len());
            let mut iter = current_level.into_iter();
            for group_size in sizes {
                let branch_ref = alloc.alloc()?;
                let mut children = Vec::with_capacity(group_size);
                let mut total: u32 = 0;
                for mut child in iter.by_ref().take(group_size) {
                    child.set_parent(branch_ref);
                    total = total
                        .checked_add(child.page_count())
                        .ok_or(PdfError::PageCountOverflow)?;
                    children.push(child);
                }
                next_level.push(PageTreeNode::Branch(PagesBranch {
                    obj_ref: branch_ref,
                    parent: None,
                    children,
                    total_page_count: total,
                    dirty: true,
                }));
            }
            current_level = next_level;
        }

        let Some(PageTreeNode::Branch(root)) = current_level.into_iter().next() else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "bottom-up builder did not produce a root PagesBranch".to_string(),
            });
        };

        Ok(Self {
            root,
            factor,
            root_changed: true,
        })
    }

    /// Replaces the content stream reference of an existing leaf page.
    ///
    /// Marks **only** the leaf [`PageLeaf`] dirty (**0 `/Pages` ancestors rewritten**) because
    /// `/Count` and `/Kids` remain unchanged.
    pub fn replace_page_content(
        &mut self,
        page_index: usize,
        new_content_ref: Ref,
    ) -> Result<TreeUpdate, PdfError> {
        let count = self.page_count();
        if page_index >= count {
            return Err(PdfError::PageIndexOutOfBounds {
                page_index,
                page_count: count,
            });
        }
        let leaf_ref = replace_leaf_content_in_branch(&mut self.root, page_index, new_content_ref)?;
        Ok(TreeUpdate {
            dirty_nodes: vec![leaf_ref],
            root_changed: false,
            root_ref: self.root.obj_ref,
        })
    }

    /// Inserts a new page at `page_index`, allocating fresh `obj_ref` and `content_ref` IDs.
    pub fn insert_page(
        &mut self,
        page_index: usize,
        alloc: &mut ObjIdAllocator,
    ) -> Result<PageInsertResult, PdfError> {
        let count = self.page_count();
        if page_index > count {
            return Err(PdfError::PageIndexOutOfBounds {
                page_index,
                page_count: count,
            });
        }
        if count >= u32::MAX as usize {
            return Err(PdfError::PageCountOverflow);
        }
        // Worst case: 1 leaf + 1 content + 1 split per level + 1 new root.
        let worst_case_refs = self.depth().saturating_add(4);
        if alloc.remaining() < worst_case_refs {
            return Err(PdfError::ObjectIdExhausted);
        }
        let content_ref = alloc.alloc()?;
        self.insert_page_with_content_unchecked(page_index, content_ref, alloc)
    }

    /// Inserts a new page at `page_index` bound to an existing `content_ref`.
    pub fn insert_page_with_content(
        &mut self,
        page_index: usize,
        content_ref: Ref,
        alloc: &mut ObjIdAllocator,
    ) -> Result<PageInsertResult, PdfError> {
        let count = self.page_count();
        if page_index > count {
            return Err(PdfError::PageIndexOutOfBounds {
                page_index,
                page_count: count,
            });
        }
        if count >= u32::MAX as usize {
            return Err(PdfError::PageCountOverflow);
        }
        // Worst case: 1 leaf + 1 split per level + 1 new root.
        let worst_case_refs = self.depth().saturating_add(3);
        if alloc.remaining() < worst_case_refs {
            return Err(PdfError::ObjectIdExhausted);
        }
        self.insert_page_with_content_unchecked(page_index, content_ref, alloc)
    }

    fn insert_page_with_content_unchecked(
        &mut self,
        page_index: usize,
        content_ref: Ref,
        alloc: &mut ObjIdAllocator,
    ) -> Result<PageInsertResult, PdfError> {
        let mut dirty_out = BTreeSet::new();
        let leaf = insert_into_branch(
            &mut self.root,
            page_index,
            page_index as u32,
            content_ref,
            self.factor,
            alloc,
            &mut dirty_out,
            0,
        )?;

        let mut split_occurred = false;
        if self.root.children.len() > self.factor.max_children {
            let new_root_ref = alloc.alloc()?;
            let right_branch = split_branch(&mut self.root, new_root_ref, alloc, &mut dirty_out)?;
            let old_root_ref = self.root.obj_ref;
            self.root.parent = Some(new_root_ref);
            self.root.dirty = true;
            dirty_out.insert(old_root_ref);

            let old_root = std::mem::replace(
                &mut self.root,
                PagesBranch {
                    obj_ref: new_root_ref,
                    parent: None,
                    children: Vec::with_capacity(2),
                    total_page_count: 0,
                    dirty: true,
                },
            );
            let total = old_root.total_page_count + right_branch.total_page_count;
            self.root.children.push(PageTreeNode::Branch(old_root));
            self.root.children.push(PageTreeNode::Branch(right_branch));
            self.root.total_page_count = total;
            dirty_out.insert(new_root_ref);
            self.root_changed = true;
            split_occurred = true;
        }

        Ok(PageInsertResult {
            leaf,
            update: TreeUpdate {
                dirty_nodes: dirty_out.into_iter().collect(),
                root_changed: split_occurred,
                root_ref: self.root.obj_ref,
            },
        })
    }

    /// Removes the leaf page at `page_index`, rebalancing/merging underflowing branches as needed.
    ///
    /// Returns [`PdfError::EmptyDocument`] if removing the page would leave zero pages.
    pub fn remove_page(&mut self, page_index: usize) -> Result<PageRemoveResult, PdfError> {
        let count = self.page_count();
        if page_index >= count {
            return Err(PdfError::PageIndexOutOfBounds {
                page_index,
                page_count: count,
            });
        }
        if count == 1 {
            return Err(PdfError::EmptyDocument);
        }

        let mut dirty_out = BTreeSet::new();
        let removed_leaf =
            remove_from_branch(&mut self.root, page_index, self.factor, &mut dirty_out, 0)?;

        let mut root_changed = false;
        while self.root.children.len() == 1
            && matches!(self.root.children.first(), Some(PageTreeNode::Branch(_)))
        {
            let Some(PageTreeNode::Branch(mut promoted)) = self.root.children.pop() else {
                break;
            };
            let old_root_ref = self.root.obj_ref;
            dirty_out.remove(&old_root_ref);
            promoted.parent = None;
            promoted.dirty = true;
            dirty_out.insert(promoted.obj_ref);
            self.root = promoted;
            self.root_changed = true;
            root_changed = true;
        }

        Ok(PageRemoveResult {
            removed_leaf,
            update: TreeUpdate {
                dirty_nodes: dirty_out.into_iter().collect(),
                root_changed,
                root_ref: self.root.obj_ref,
            },
        })
    }

    /// Returns a reference to the root `/Pages` branch node.
    #[must_use]
    pub const fn root(&self) -> &PagesBranch {
        &self.root
    }

    /// Returns the indirect object reference of the root `/Pages` node.
    #[must_use]
    pub const fn root_ref(&self) -> Ref {
        self.root.obj_ref
    }

    /// Returns `true` if the root `/Pages` reference changed since the last [`Self::clear_dirty`].
    #[must_use]
    pub const fn root_changed(&self) -> bool {
        self.root_changed
    }

    /// Returns the total number of pages in this tree.
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.root.total_page_count as usize
    }

    /// Returns the configured [`BranchingFactor`].
    #[must_use]
    pub const fn branching_factor(&self) -> BranchingFactor {
        self.factor
    }

    /// Returns the height of the tree in `/Pages` branch levels (a single-branch tree has depth `1`).
    #[must_use]
    pub fn depth(&self) -> usize {
        let mut depth = 1usize;
        let mut cursor = &self.root;
        while let Some(PageTreeNode::Branch(next)) = cursor.children.first() {
            depth += 1;
            cursor = next;
        }
        depth
    }

    /// Looks up a [`PageLeaf`] by 0-based `page_index`.
    #[must_use]
    pub fn page(&self, page_index: usize) -> Option<&PageLeaf> {
        if page_index >= self.page_count() {
            return None;
        }
        find_leaf(&self.root, page_index)
    }

    /// Returns the indirect object reference for the `/Page` at `page_index`, if present.
    #[must_use]
    pub fn page_ref(&self, page_index: usize) -> Option<Ref> {
        self.page(page_index).map(|leaf| leaf.obj_ref)
    }

    /// Returns all leaf `/Page` nodes in document order.
    #[must_use]
    pub fn leaves(&self) -> Vec<&PageLeaf> {
        let mut out = Vec::with_capacity(self.page_count());
        collect_leaves(&self.root, &mut out);
        out
    }

    /// Returns all currently dirty indirect object references in deterministic pre-order.
    #[must_use]
    pub fn dirty_refs(&self) -> Vec<Ref> {
        let mut out = Vec::new();
        collect_dirty_refs(&self.root, &mut out);
        out
    }

    /// Returns all currently dirty `/Pages` branch nodes in deterministic pre-order.
    #[must_use]
    pub fn dirty_branches(&self) -> Vec<&PagesBranch> {
        let mut out = Vec::new();
        collect_dirty_branches(&self.root, &mut out);
        out
    }

    /// Returns all currently dirty `/Page` leaf nodes in deterministic document order.
    #[must_use]
    pub fn dirty_leaves(&self) -> Vec<&PageLeaf> {
        let mut out = Vec::new();
        collect_dirty_leaves(&self.root, &mut out);
        out
    }

    /// Clears all dirty flags across the tree and resets [`Self::root_changed`].
    pub fn clear_dirty(&mut self) {
        self.root.dirty = false;
        for child in &mut self.root.children {
            child.clear_dirty();
        }
        self.root_changed = false;
    }

    /// Captures the current dirty set into a [`TreeUpdate`] and clears all dirty flags.
    pub fn take_dirty(&mut self) -> TreeUpdate {
        let update = TreeUpdate {
            dirty_nodes: self.dirty_refs(),
            root_changed: self.root_changed,
            root_ref: self.root.obj_ref,
        };
        self.clear_dirty();
        update
    }

    /// Verifies every structural invariant required by ISO 32000-2 §7.7.3 and B-tree balance:
    /// - Root has `parent == None` and is not a unary branch pointing to another branch.
    /// - All nodes have unique `obj_ref`s.
    /// - Every non-root branch has `min_children <= children.len() <= max_children`.
    /// - Every branch's `total_page_count` equals the exact sum of its children's counts.
    /// - Every child's `parent` strictly matches its enclosing branch's `obj_ref`.
    /// - All leaf `/Page` nodes lie at the same depth, bounded by `MAX_TREE_DEPTH` and the B-tree
    ///   logarithmic height bound.
    /// - Leaf `page_index` values form the exact contiguous sequence `0..page_count`.
    pub fn verify_invariants(&self) -> Result<(), PdfError> {
        if self.root.parent.is_some() {
            return Err(PdfError::TreeInvariantViolation {
                reason: "root /Pages node must have parent == None".to_string(),
            });
        }
        if self.root.total_page_count == 0 {
            return Err(PdfError::TreeInvariantViolation {
                reason: "root /Pages total_page_count must be >= 1".to_string(),
            });
        }
        if self.root.children.is_empty() {
            return Err(PdfError::TreeInvariantViolation {
                reason: "root /Pages node has no children".to_string(),
            });
        }
        if self.root.children.len() > self.factor.max_children {
            return Err(PdfError::TreeInvariantViolation {
                reason: format!(
                    "root has {} children, exceeding max_children {}",
                    self.root.children.len(),
                    self.factor.max_children
                ),
            });
        }
        if self.root.children.len() == 1
            && matches!(self.root.children.first(), Some(PageTreeNode::Branch(_)))
        {
            return Err(PdfError::TreeInvariantViolation {
                reason: "root /Pages node cannot be a unary wrapper over another branch"
                    .to_string(),
            });
        }

        let mut seen_refs = BTreeSet::new();
        let mut leaf_depth: Option<usize> = None;
        let mut next_page_index: u32 = 0;

        let counted = verify_branch(
            &self.root,
            None,
            1,
            self.factor,
            &mut seen_refs,
            &mut leaf_depth,
            &mut next_page_index,
        )?;

        if counted != self.root.total_page_count {
            return Err(PdfError::TreeInvariantViolation {
                reason: format!(
                    "root count mismatch: stored {}, computed {counted}",
                    self.root.total_page_count
                ),
            });
        }
        if next_page_index != counted {
            return Err(PdfError::TreeInvariantViolation {
                reason: format!(
                    "leaf count mismatch: visited {next_page_index}, expected {counted}"
                ),
            });
        }

        let actual_depth = leaf_depth.unwrap_or(1);
        let max_depth = max_expected_depth(counted as usize, self.factor.min_children);
        if actual_depth > MAX_TREE_DEPTH || actual_depth > max_depth {
            return Err(PdfError::TreeInvariantViolation {
                reason: format!(
                    "tree depth {actual_depth} exceeds bound {max_depth} (limit {MAX_TREE_DEPTH}) for {counted} pages"
                ),
            });
        }

        Ok(())
    }
}

fn plan_initial_groups(
    page_count: usize,
    factor: BranchingFactor,
) -> Result<Vec<Vec<usize>>, PdfError> {
    let target = factor.target_fill();
    let mut levels = Vec::new();
    let mut count = page_count;

    loop {
        if count <= factor.max_children && (count < factor.min_children * 2 || count <= target) {
            levels.push(vec![count]);
            break;
        }
        let min_groups = count.div_ceil(factor.max_children);
        let max_groups = count / factor.min_children;
        let num_groups = count.div_ceil(target).clamp(min_groups, max_groups);
        let base = count / num_groups;
        let rem = count % num_groups;
        let mut sizes = Vec::with_capacity(num_groups);
        for i in 0..num_groups {
            sizes.push(if i < rem { base + 1 } else { base });
        }
        levels.push(sizes);
        count = num_groups;
        if levels.len() > MAX_TREE_DEPTH {
            return Err(PdfError::TreeInvariantViolation {
                reason: "initial tree planning exceeded MAX_TREE_DEPTH".to_string(),
            });
        }
    }

    Ok(levels)
}

fn max_expected_depth(page_count: usize, min_children: usize) -> usize {
    if page_count <= 1 {
        return 1;
    }
    // For a B-tree of depth d >= 2, the minimum number of leaves is 2 * min_children^(d - 1).
    let mut depth = 1usize;
    let mut min_leaves = 2usize;
    while min_leaves <= page_count {
        depth += 1;
        match min_leaves.checked_mul(min_children) {
            Some(next) => min_leaves = next,
            None => break,
        }
    }
    depth
}

fn replace_leaf_content_in_branch(
    branch: &mut PagesBranch,
    mut rel_index: usize,
    new_content_ref: Ref,
) -> Result<Ref, PdfError> {
    for child in &mut branch.children {
        let child_pages = child.page_count() as usize;
        if rel_index < child_pages {
            return match child {
                PageTreeNode::Leaf(leaf) => {
                    leaf.content_ref = new_content_ref;
                    leaf.dirty = true;
                    Ok(leaf.obj_ref)
                }
                PageTreeNode::Branch(sub) => {
                    replace_leaf_content_in_branch(sub, rel_index, new_content_ref)
                }
            };
        }
        rel_index -= child_pages;
    }
    Err(PdfError::TreeInvariantViolation {
        reason: "page index could not be resolved during replace".to_string(),
    })
}

fn branch_is_leaf_parent(branch: &PagesBranch) -> bool {
    matches!(branch.children.first(), Some(PageTreeNode::Leaf(_)))
}

#[allow(clippy::too_many_arguments)]
fn insert_into_branch(
    branch: &mut PagesBranch,
    rel_index: usize,
    abs_page_index: u32,
    content_ref: Ref,
    factor: BranchingFactor,
    alloc: &mut ObjIdAllocator,
    dirty_out: &mut BTreeSet<Ref>,
    depth: usize,
) -> Result<PageLeaf, PdfError> {
    if depth >= MAX_TREE_DEPTH {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!("insert exceeded MAX_TREE_DEPTH ({MAX_TREE_DEPTH})"),
        });
    }

    if branch_is_leaf_parent(branch) || branch.children.is_empty() {
        let leaf_ref = alloc.alloc()?;
        let leaf = PageLeaf {
            obj_ref: leaf_ref,
            content_ref,
            parent: branch.obj_ref,
            page_index: abs_page_index,
            dirty: true,
        };
        let insert_pos = rel_index.min(branch.children.len());
        branch
            .children
            .insert(insert_pos, PageTreeNode::Leaf(leaf.clone()));
        for sibling in &mut branch.children[(insert_pos + 1)..] {
            // Shifting in-memory page_index does not alter the PDF /Page dictionary.
            sibling.shift_page_indices(1);
        }
        branch.total_page_count = branch
            .total_page_count
            .checked_add(1)
            .ok_or(PdfError::PageCountOverflow)?;
        branch.dirty = true;
        dirty_out.insert(branch.obj_ref);
        dirty_out.insert(leaf_ref);
        return Ok(leaf);
    }

    // Internal branch: descend into the child owning `rel_index` (or last child when appending).
    let mut offset = 0usize;
    let mut child_idx = branch.children.len() - 1;
    let mut child_rel = 0usize;
    for (idx, child) in branch.children.iter().enumerate() {
        let count = child.page_count() as usize;
        if rel_index < offset + count || idx == branch.children.len() - 1 {
            child_idx = idx;
            child_rel = rel_index - offset;
            break;
        }
        offset += count;
    }

    let inserted_leaf = match &mut branch.children[child_idx] {
        PageTreeNode::Branch(sub) => insert_into_branch(
            sub,
            child_rel,
            abs_page_index,
            content_ref,
            factor,
            alloc,
            dirty_out,
            depth + 1,
        )?,
        PageTreeNode::Leaf(_) => {
            return Err(PdfError::TreeInvariantViolation {
                reason: "encountered unexpected leaf in internal branch".to_string(),
            });
        }
    };

    branch.total_page_count = branch
        .total_page_count
        .checked_add(1)
        .ok_or(PdfError::PageCountOverflow)?;
    branch.dirty = true;
    dirty_out.insert(branch.obj_ref);

    // Shift right siblings BEFORE inserting any newly split sibling so moved leaves are not
    // shifted twice (their indices were already updated inside the recursive call).
    for sibling in &mut branch.children[(child_idx + 1)..] {
        sibling.shift_page_indices(1);
    }

    let needs_split = matches!(
        &branch.children[child_idx],
        PageTreeNode::Branch(sub) if sub.children.len() > factor.max_children
    );
    if needs_split && let PageTreeNode::Branch(sub) = &mut branch.children[child_idx] {
        let right = split_branch(sub, branch.obj_ref, alloc, dirty_out)?;
        branch
            .children
            .insert(child_idx + 1, PageTreeNode::Branch(right));
    }

    Ok(inserted_leaf)
}

fn split_branch(
    left: &mut PagesBranch,
    parent_ref: Ref,
    alloc: &mut ObjIdAllocator,
    dirty_out: &mut BTreeSet<Ref>,
) -> Result<PagesBranch, PdfError> {
    let mid = left.children.len() / 2;
    let right_ref = alloc.alloc()?;
    let mut right_children = left.children.split_off(mid);

    let mut right_count = 0u32;
    for child in &mut right_children {
        child.set_parent(right_ref);
        // Moving a child to a new parent changes its PDF /Parent entry.
        child.mark_dirty(dirty_out);
        right_count = right_count
            .checked_add(child.page_count())
            .ok_or(PdfError::PageCountOverflow)?;
    }

    left.total_page_count -= right_count;
    left.dirty = true;
    dirty_out.insert(left.obj_ref);
    dirty_out.insert(right_ref);

    Ok(PagesBranch {
        obj_ref: right_ref,
        parent: Some(parent_ref),
        children: right_children,
        total_page_count: right_count,
        dirty: true,
    })
}

fn remove_from_branch(
    branch: &mut PagesBranch,
    rel_index: usize,
    factor: BranchingFactor,
    dirty_out: &mut BTreeSet<Ref>,
    depth: usize,
) -> Result<PageLeaf, PdfError> {
    if depth >= MAX_TREE_DEPTH {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!("remove exceeded MAX_TREE_DEPTH ({MAX_TREE_DEPTH})"),
        });
    }

    if branch_is_leaf_parent(branch) {
        let PageTreeNode::Leaf(removed) = branch.children.remove(rel_index) else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected leaf node in leaf-parent branch".to_string(),
            });
        };
        for sibling in &mut branch.children[rel_index..] {
            sibling.shift_page_indices(-1);
        }
        branch.total_page_count -= 1;
        branch.dirty = true;
        dirty_out.insert(branch.obj_ref);
        return Ok(removed);
    }

    let mut offset = 0usize;
    let mut child_idx = 0usize;
    let mut child_rel = 0usize;
    let mut found = false;
    for (idx, child) in branch.children.iter().enumerate() {
        let count = child.page_count() as usize;
        if rel_index < offset + count {
            child_idx = idx;
            child_rel = rel_index - offset;
            found = true;
            break;
        }
        offset += count;
    }
    if !found {
        return Err(PdfError::TreeInvariantViolation {
            reason: "page index could not be resolved during remove".to_string(),
        });
    }

    let removed = match &mut branch.children[child_idx] {
        PageTreeNode::Branch(sub) => {
            remove_from_branch(sub, child_rel, factor, dirty_out, depth + 1)?
        }
        PageTreeNode::Leaf(_) => {
            return Err(PdfError::TreeInvariantViolation {
                reason: "encountered unexpected leaf in internal branch".to_string(),
            });
        }
    };

    branch.total_page_count -= 1;
    branch.dirty = true;
    dirty_out.insert(branch.obj_ref);

    for sibling in &mut branch.children[(child_idx + 1)..] {
        sibling.shift_page_indices(-1);
    }

    let underflow = matches!(
        &branch.children[child_idx],
        PageTreeNode::Branch(sub) if sub.children.len() < factor.min_children
    );
    if underflow {
        rebalance_child(branch, child_idx, factor, dirty_out)?;
    }

    Ok(removed)
}

fn rebalance_child(
    parent: &mut PagesBranch,
    child_idx: usize,
    factor: BranchingFactor,
    dirty_out: &mut BTreeSet<Ref>,
) -> Result<(), PdfError> {
    let can_borrow_left = child_idx > 0
        && matches!(
            &parent.children[child_idx - 1],
            PageTreeNode::Branch(left) if left.children.len() > factor.min_children
        );
    if can_borrow_left {
        let (left_slice, right_slice) = parent.children.split_at_mut(child_idx);
        let (PageTreeNode::Branch(left), PageTreeNode::Branch(target)) =
            (&mut left_slice[child_idx - 1], &mut right_slice[0])
        else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected branch nodes while borrowing from left sibling".to_string(),
            });
        };
        if let Some(mut moved) = left.children.pop() {
            let moved_pages = moved.page_count();
            moved.set_parent(target.obj_ref);
            moved.mark_dirty(dirty_out);
            target.children.insert(0, moved);
            left.total_page_count -= moved_pages;
            target.total_page_count += moved_pages;
            left.dirty = true;
            target.dirty = true;
            dirty_out.insert(left.obj_ref);
            dirty_out.insert(target.obj_ref);
        }
        return Ok(());
    }

    let can_borrow_right = child_idx + 1 < parent.children.len()
        && matches!(
            &parent.children[child_idx + 1],
            PageTreeNode::Branch(right) if right.children.len() > factor.min_children
        );
    if can_borrow_right {
        let (left_slice, right_slice) = parent.children.split_at_mut(child_idx + 1);
        let (PageTreeNode::Branch(target), PageTreeNode::Branch(right)) =
            (&mut left_slice[child_idx], &mut right_slice[0])
        else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected branch nodes while borrowing from right sibling".to_string(),
            });
        };
        if !right.children.is_empty() {
            let mut moved = right.children.remove(0);
            let moved_pages = moved.page_count();
            moved.set_parent(target.obj_ref);
            moved.mark_dirty(dirty_out);
            target.children.push(moved);
            right.total_page_count -= moved_pages;
            target.total_page_count += moved_pages;
            right.dirty = true;
            target.dirty = true;
            dirty_out.insert(right.obj_ref);
            dirty_out.insert(target.obj_ref);
        }
        return Ok(());
    }

    // Cannot borrow: merge with left sibling if available, otherwise right sibling.
    if child_idx > 0 {
        let PageTreeNode::Branch(removed_branch) = parent.children.remove(child_idx) else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected branch node while merging with left sibling".to_string(),
            });
        };
        dirty_out.remove(&removed_branch.obj_ref);
        let PageTreeNode::Branch(left) = &mut parent.children[child_idx - 1] else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected left branch node during merge".to_string(),
            });
        };
        for mut moved in removed_branch.children {
            moved.set_parent(left.obj_ref);
            moved.mark_dirty(dirty_out);
            left.children.push(moved);
        }
        left.total_page_count += removed_branch.total_page_count;
        left.dirty = true;
        dirty_out.insert(left.obj_ref);
    } else if child_idx + 1 < parent.children.len() {
        let PageTreeNode::Branch(removed_branch) = parent.children.remove(child_idx + 1) else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected right branch node while merging".to_string(),
            });
        };
        dirty_out.remove(&removed_branch.obj_ref);
        let PageTreeNode::Branch(target) = &mut parent.children[child_idx] else {
            return Err(PdfError::TreeInvariantViolation {
                reason: "expected target branch node during merge".to_string(),
            });
        };
        for mut moved in removed_branch.children {
            moved.set_parent(target.obj_ref);
            moved.mark_dirty(dirty_out);
            target.children.push(moved);
        }
        target.total_page_count += removed_branch.total_page_count;
        target.dirty = true;
        dirty_out.insert(target.obj_ref);
    }

    Ok(())
}

fn find_leaf(branch: &PagesBranch, mut rel_index: usize) -> Option<&PageLeaf> {
    for child in &branch.children {
        let count = child.page_count() as usize;
        if rel_index < count {
            return match child {
                PageTreeNode::Leaf(leaf) => Some(leaf),
                PageTreeNode::Branch(sub) => find_leaf(sub, rel_index),
            };
        }
        rel_index -= count;
    }
    None
}

fn collect_leaves<'a>(branch: &'a PagesBranch, out: &mut Vec<&'a PageLeaf>) {
    for child in &branch.children {
        match child {
            PageTreeNode::Leaf(leaf) => out.push(leaf),
            PageTreeNode::Branch(sub) => collect_leaves(sub, out),
        }
    }
}

fn collect_dirty_refs(branch: &PagesBranch, out: &mut Vec<Ref>) {
    if branch.dirty {
        out.push(branch.obj_ref);
    }
    for child in &branch.children {
        match child {
            PageTreeNode::Branch(sub) => collect_dirty_refs(sub, out),
            PageTreeNode::Leaf(leaf) if leaf.dirty => out.push(leaf.obj_ref),
            PageTreeNode::Leaf(_) => {}
        }
    }
}

fn collect_dirty_branches<'a>(branch: &'a PagesBranch, out: &mut Vec<&'a PagesBranch>) {
    if branch.dirty {
        out.push(branch);
    }
    for child in &branch.children {
        if let PageTreeNode::Branch(sub) = child {
            collect_dirty_branches(sub, out);
        }
    }
}

fn collect_dirty_leaves<'a>(branch: &'a PagesBranch, out: &mut Vec<&'a PageLeaf>) {
    for child in &branch.children {
        match child {
            PageTreeNode::Branch(sub) => collect_dirty_leaves(sub, out),
            PageTreeNode::Leaf(leaf) if leaf.dirty => out.push(leaf),
            PageTreeNode::Leaf(_) => {}
        }
    }
}

fn verify_branch(
    branch: &PagesBranch,
    expected_parent: Option<Ref>,
    depth: usize,
    factor: BranchingFactor,
    seen_refs: &mut BTreeSet<Ref>,
    leaf_depth: &mut Option<usize>,
    next_page_index: &mut u32,
) -> Result<u32, PdfError> {
    if depth > MAX_TREE_DEPTH {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!("tree depth exceeded MAX_TREE_DEPTH ({MAX_TREE_DEPTH})"),
        });
    }
    if branch.parent != expected_parent {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!(
                "branch {:?} parent mismatch: stored {:?}, expected {:?}",
                branch.obj_ref, branch.parent, expected_parent
            ),
        });
    }
    if !seen_refs.insert(branch.obj_ref) {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!("duplicate indirect object ref {:?}", branch.obj_ref),
        });
    }
    if expected_parent.is_some()
        && (branch.children.len() < factor.min_children
            || branch.children.len() > factor.max_children)
    {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!(
                "non-root branch {:?} has {} children (expected {}..={})",
                branch.obj_ref,
                branch.children.len(),
                factor.min_children,
                factor.max_children
            ),
        });
    }

    let mut sum = 0u32;
    let mut saw_leaf = false;
    let mut saw_branch = false;
    for child in &branch.children {
        match child {
            PageTreeNode::Leaf(leaf) => {
                saw_leaf = true;
                if leaf.parent != branch.obj_ref {
                    return Err(PdfError::TreeInvariantViolation {
                        reason: format!(
                            "leaf {:?} parent mismatch: stored {:?}, expected {:?}",
                            leaf.obj_ref, leaf.parent, branch.obj_ref
                        ),
                    });
                }
                if !seen_refs.insert(leaf.obj_ref) {
                    return Err(PdfError::TreeInvariantViolation {
                        reason: format!("duplicate indirect object ref {:?}", leaf.obj_ref),
                    });
                }
                match *leaf_depth {
                    None => *leaf_depth = Some(depth),
                    Some(d) if d == depth => {}
                    Some(d) => {
                        return Err(PdfError::TreeInvariantViolation {
                            reason: format!(
                                "inconsistent leaf depth: expected {d}, found {depth} at {:?}",
                                leaf.obj_ref
                            ),
                        });
                    }
                }
                if leaf.page_index != *next_page_index {
                    return Err(PdfError::TreeInvariantViolation {
                        reason: format!(
                            "leaf {:?} page_index mismatch: stored {}, expected {}",
                            leaf.obj_ref, leaf.page_index, *next_page_index
                        ),
                    });
                }
                *next_page_index = next_page_index
                    .checked_add(1)
                    .ok_or(PdfError::PageCountOverflow)?;
                sum = sum.checked_add(1).ok_or(PdfError::PageCountOverflow)?;
            }
            PageTreeNode::Branch(sub) => {
                saw_branch = true;
                let sub_count = verify_branch(
                    sub,
                    Some(branch.obj_ref),
                    depth + 1,
                    factor,
                    seen_refs,
                    leaf_depth,
                    next_page_index,
                )?;
                sum = sum
                    .checked_add(sub_count)
                    .ok_or(PdfError::PageCountOverflow)?;
            }
        }
    }

    if saw_leaf && saw_branch {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!(
                "branch {:?} mixes leaf and branch children at the same level",
                branch.obj_ref
            ),
        });
    }
    if branch.total_page_count != sum {
        return Err(PdfError::TreeInvariantViolation {
            reason: format!(
                "branch {:?} count mismatch: stored {}, computed {sum}",
                branch.obj_ref, branch.total_page_count
            ),
        });
    }

    Ok(sum)
}
