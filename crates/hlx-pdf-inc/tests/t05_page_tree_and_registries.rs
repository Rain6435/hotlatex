#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use hlx_pdf_inc::{
    BalancedPageTree, BranchingFactor, CidWidthEntry, DEFAULT_MAX_CHILDREN, DEFAULT_MIN_CHILDREN,
    FontProgramFormat, LiveFontRegistry, LiveImageRegistry, MAX_OBJECT_ID, ObjIdAllocator,
    PdfError, REFS_PER_LIVE_FONT, Ref,
};
use hlx_scene::{
    Color, ContentHash, FontDescriptor, FontId, FontStyle, GlyphRun, GroupItem, ImageDescriptor,
    ImageFormat, ImageItem, ItemId, PageScene, Point, PositionedGlyph, Rect, ResourceRegistry,
    SceneItem, SceneKind, Size, SpanId, Transform2D,
};

// ---------------------------------------------------------------------------
// Minimal deterministic TrueType (.ttf) synthesizer (no OS font dependencies)
// ---------------------------------------------------------------------------

struct TtfBuilder {
    units_per_em: u16,
    ascender: i16,
    descender: i16,
    cap_height: i16,
    italic_angle_deg: i16,
    is_fixed_pitch: bool,
    postscript_name: String,
    glyph_widths: Vec<u16>,
    /// Sorted `(codepoint, gid)` BMP entries for `cmap` format 4.
    bmp_mappings: Vec<(u16, u16)>,
    /// Optional SMP `(codepoint, gid)` entries for `cmap` format 12.
    smp_mappings: Vec<(u32, u16)>,
    include_glyf: bool,
}

impl TtfBuilder {
    fn sample_with_unicode(units_per_em: u16) -> Self {
        Self {
            units_per_em,
            ascender: 1600,
            descender: -400,
            cap_height: 1400,
            italic_angle_deg: 0,
            is_fixed_pitch: false,
            postscript_name: "HLXTest-Regular".to_string(),
            // GID 0: .notdef, 1: 'A', 2: 'B', 3: 'λ', 4: '𝑎' (U+1D44E), 5..=8: uniform widths
            glyph_widths: vec![1000, 1200, 1300, 1100, 1000, 1000, 1000, 800, 800],
            bmp_mappings: vec![(b'A' as u16, 1), (b'B' as u16, 2), (0x03BB, 3)],
            smp_mappings: vec![(0x1D44E, 4)],
            include_glyf: true,
        }
    }

    fn build(&self) -> Vec<u8> {
        let num_glyphs = self.glyph_widths.len() as u16;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

        // head (54 bytes)
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // major/minor version
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
        head[18..20].copy_from_slice(&self.units_per_em.to_be_bytes());
        head[36..38].copy_from_slice(&(-100i16).to_be_bytes()); // xMin
        head[38..40].copy_from_slice(&self.descender.to_be_bytes()); // yMin
        head[40..42].copy_from_slice(&1400i16.to_be_bytes()); // xMax
        head[42..44].copy_from_slice(&self.ascender.to_be_bytes()); // yMax
        head[50..52].copy_from_slice(&0i16.to_be_bytes()); // indexToLocFormat = short
        tables.push((*b"head", head));

        // hhea (36 bytes)
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&self.ascender.to_be_bytes());
        hhea[6..8].copy_from_slice(&self.descender.to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"hhea", hhea));

        // maxp (32 bytes, version 1.0)
        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"maxp", maxp));

        // hmtx
        let mut hmtx = Vec::with_capacity(self.glyph_widths.len() * 4);
        for &w in &self.glyph_widths {
            hmtx.extend_from_slice(&w.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }
        tables.push((*b"hmtx", hmtx));

        // loca (short format: num_glyphs + 1 u16 entries)
        tables.push((*b"loca", vec![0u8; (self.glyph_widths.len() + 1) * 2]));

        // glyf (optional so tests can omit outlines)
        if self.include_glyf {
            tables.push((*b"glyf", vec![0u8; 4]));
        }

        // OS/2 (version 4, 96 bytes)
        let mut os2 = vec![0u8; 96];
        os2[0..2].copy_from_slice(&4u16.to_be_bytes()); // version
        os2[68..70].copy_from_slice(&self.ascender.to_be_bytes()); // sTypoAscender
        os2[70..72].copy_from_slice(&self.descender.to_be_bytes()); // sTypoDescender
        os2[88..90].copy_from_slice(&self.cap_height.to_be_bytes()); // sCapHeight
        tables.push((*b"OS/2", os2));

        // post (version 3.0, 32 bytes)
        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
        let fixed_angle = (i32::from(self.italic_angle_deg)) << 16;
        post[4..8].copy_from_slice(&fixed_angle.to_be_bytes());
        let fixed_pitch: u32 = u32::from(self.is_fixed_pitch);
        post[12..16].copy_from_slice(&fixed_pitch.to_be_bytes());
        tables.push((*b"post", post));

        // name (single PostScript name record, platform 3, encoding 1, UTF-16BE)
        let mut ps_utf16 = Vec::new();
        for unit in self.postscript_name.encode_utf16() {
            ps_utf16.extend_from_slice(&unit.to_be_bytes());
        }
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes()); // format
        name.extend_from_slice(&1u16.to_be_bytes()); // count
        name.extend_from_slice(&18u16.to_be_bytes()); // stringOffset (6 + 12)
        name.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
        name.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
        name.extend_from_slice(&0x0409u16.to_be_bytes()); // languageID = en-US
        name.extend_from_slice(&6u16.to_be_bytes()); // nameID = PostScript name
        name.extend_from_slice(&(ps_utf16.len() as u16).to_be_bytes());
        name.extend_from_slice(&0u16.to_be_bytes()); // offset
        name.extend_from_slice(&ps_utf16);
        tables.push((*b"name", name));

        // cmap (format 4 + optional format 12)
        tables.push((*b"cmap", self.build_cmap()));

        // OpenType requires table records sorted by tag.
        tables.sort_by_key(|(tag, _)| *tag);

        let num_tables = tables.len() as u16;
        let header_size = 12 + tables.len() * 16;
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&num_tables.to_be_bytes());
        let search_range = (num_tables.next_power_of_two() / 2) * 16;
        let entry_selector = (num_tables.next_power_of_two() / 2).trailing_zeros() as u16;
        let range_shift = num_tables * 16 - search_range;
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());

        let mut offset = header_size;
        let mut body = Vec::new();
        for (tag, data) in &tables {
            let len = data.len();
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes()); // checkSum (unused by ttf-parser)
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(len as u32).to_be_bytes());
            body.extend_from_slice(data);
            let pad = (4 - (len % 4)) % 4;
            body.extend(std::iter::repeat_n(0u8, pad));
            offset += len + pad;
        }
        out.extend_from_slice(&body);
        out
    }

    fn build_cmap(&self) -> Vec<u8> {
        let mut fmt4_entries = self.bmp_mappings.clone();
        fmt4_entries.sort_by_key(|&(cp, _)| cp);
        // Sentinel segment 0xFFFF -> 0x0000.
        let seg_count = fmt4_entries.len() + 1;
        let seg_count_x2 = (seg_count * 2) as u16;
        let fmt4_len = 14 + 2 + seg_count * 8;
        let mut fmt4 = Vec::with_capacity(fmt4_len);
        fmt4.extend_from_slice(&4u16.to_be_bytes()); // format
        fmt4.extend_from_slice(&(fmt4_len as u16).to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes()); // language
        fmt4.extend_from_slice(&seg_count_x2.to_be_bytes());
        let search_range = (seg_count.next_power_of_two() / 2) * 2;
        fmt4.extend_from_slice(&(search_range as u16).to_be_bytes());
        let entry_selector = (seg_count.next_power_of_two() / 2).trailing_zeros() as u16;
        fmt4.extend_from_slice(&entry_selector.to_be_bytes());
        let range_shift = seg_count_x2 - search_range as u16;
        fmt4.extend_from_slice(&range_shift.to_be_bytes());
        // endCode
        for &(cp, _) in &fmt4_entries {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        // reservedPad
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        // startCode
        for &(cp, _) in &fmt4_entries {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        // idDelta
        for &(cp, gid) in &fmt4_entries {
            let delta = gid.wrapping_sub(cp) as i16;
            fmt4.extend_from_slice(&delta.to_be_bytes());
        }
        fmt4.extend_from_slice(&1i16.to_be_bytes());
        // idRangeOffset (all 0)
        for _ in 0..seg_count {
            fmt4.extend_from_slice(&0u16.to_be_bytes());
        }

        let mut all_fmt12: Vec<(u32, u16)> = self
            .bmp_mappings
            .iter()
            .map(|&(cp, gid)| (u32::from(cp), gid))
            .chain(self.smp_mappings.iter().copied())
            .collect();
        all_fmt12.sort_by_key(|&(cp, _)| cp);

        let has_fmt12 = !self.smp_mappings.is_empty();
        let num_records: u16 = if has_fmt12 { 2 } else { 1 };
        let fmt4_offset = 4u32 + u32::from(num_records) * 8;
        let fmt12_offset = fmt4_offset + fmt4.len() as u32;

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes()); // version
        cmap.extend_from_slice(&num_records.to_be_bytes());
        // Record 0: Windows Unicode BMP (format 4)
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&fmt4_offset.to_be_bytes());

        if has_fmt12 {
            // Record 1: Windows Unicode Full Repertoire (format 12)
            cmap.extend_from_slice(&3u16.to_be_bytes());
            cmap.extend_from_slice(&10u16.to_be_bytes());
            cmap.extend_from_slice(&fmt12_offset.to_be_bytes());
        }

        cmap.extend_from_slice(&fmt4);

        if has_fmt12 {
            let fmt12_len = 16 + all_fmt12.len() * 12;
            cmap.extend_from_slice(&12u16.to_be_bytes()); // format
            cmap.extend_from_slice(&0u16.to_be_bytes()); // reserved
            cmap.extend_from_slice(&(fmt12_len as u32).to_be_bytes());
            cmap.extend_from_slice(&0u32.to_be_bytes()); // language
            cmap.extend_from_slice(&(all_fmt12.len() as u32).to_be_bytes());
            for &(cp, gid) in &all_fmt12 {
                cmap.extend_from_slice(&cp.to_be_bytes()); // startCharCode
                cmap.extend_from_slice(&cp.to_be_bytes()); // endCharCode
                cmap.extend_from_slice(&u32::from(gid).to_be_bytes()); // startGlyphID
            }
        }

        cmap
    }
}

// Deterministic xorshift64 PRNG (no external dependencies).
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

// ---------------------------------------------------------------------------
// 1. ObjIdAllocator tests
// ---------------------------------------------------------------------------

#[test]
fn allocator_starts_at_one_and_tracks_size_accurately() {
    let mut alloc = ObjIdAllocator::new();
    assert_eq!(alloc.next_id(), 1);
    assert_eq!(alloc.allocated_count(), 0);
    assert_eq!(alloc.max_allocated(), None);

    let r1 = alloc.alloc().unwrap();
    let r2 = alloc.alloc().unwrap();
    assert_eq!(r1, Ref::new(1));
    assert_eq!(r2, Ref::new(2));
    assert_eq!(alloc.next_id(), 3);
    assert_eq!(alloc.allocated_count(), 2);
    assert_eq!(alloc.max_allocated(), Some(Ref::new(2)));

    let batch = alloc.alloc_n(4).unwrap();
    assert_eq!(
        batch,
        vec![Ref::new(3), Ref::new(4), Ref::new(5), Ref::new(6)]
    );
    assert_eq!(alloc.next_id(), 7);
}

#[test]
fn allocator_handles_exhaustion_atomically() {
    assert_eq!(
        ObjIdAllocator::starting_at(0),
        Err(PdfError::ObjectIdExhausted)
    );
    assert_eq!(
        ObjIdAllocator::starting_at(-5),
        Err(PdfError::ObjectIdExhausted)
    );

    let mut alloc = ObjIdAllocator::starting_at(MAX_OBJECT_ID - 1).unwrap();
    assert_eq!(alloc.remaining(), 2);
    // Asking for more than remaining must not advance next_id.
    assert_eq!(alloc.alloc_n(3), Err(PdfError::ObjectIdExhausted));
    assert_eq!(alloc.next_id(), MAX_OBJECT_ID - 1);

    let pair = alloc.alloc_n(2).unwrap();
    assert_eq!(
        pair,
        vec![Ref::new(MAX_OBJECT_ID - 1), Ref::new(MAX_OBJECT_ID)]
    );
    assert_eq!(alloc.next_id(), i32::MAX);
    assert_eq!(alloc.remaining(), 0);
    assert_eq!(alloc.alloc(), Err(PdfError::ObjectIdExhausted));
}

// ---------------------------------------------------------------------------
// 2. BalancedPageTree complexity & edge-case tests (T05 AC #1)
// ---------------------------------------------------------------------------

#[test]
fn balanced_tree_1000_pages_complexity_and_invariants() {
    let mut alloc = ObjIdAllocator::new();
    let mut tree = BalancedPageTree::build_initial(1_000, &mut alloc).unwrap();
    assert_eq!(tree.page_count(), 1_000);
    assert_eq!(tree.branching_factor(), BranchingFactor::default());
    assert_eq!(tree.branching_factor().min_children, DEFAULT_MIN_CHILDREN);
    assert_eq!(tree.branching_factor().max_children, DEFAULT_MAX_CHILDREN);
    assert!(tree.root_changed());
    tree.verify_invariants().unwrap();
    tree.clear_dirty();
    assert!(tree.dirty_refs().is_empty());
    assert!(!tree.root_changed());

    let expected_snapshot: Vec<(Ref, Ref)> = tree
        .leaves()
        .into_iter()
        .map(|l| (l.obj_ref, l.content_ref))
        .collect();

    // replace_page_content(500, ...) marks EXACTLY 1 node dirty (leaf only, 0 /Pages ancestors).
    let new_content = alloc.alloc().unwrap();
    let replace_update = tree.replace_page_content(500, new_content).unwrap();
    assert_eq!(replace_update.dirty_nodes.len(), 1);
    assert_eq!(tree.dirty_refs().len(), 1);
    assert!(tree.dirty_branches().is_empty());
    assert_eq!(tree.dirty_leaves().len(), 1);
    assert!(!replace_update.root_changed);
    assert_eq!(tree.page(500).unwrap().content_ref, new_content);
    assert_eq!(
        replace_update.dirty_nodes[0],
        tree.page(500).unwrap().obj_ref
    );
    tree.verify_invariants().unwrap();

    // take_dirty clears all dirty flags and reports the same leaf.
    let taken = tree.take_dirty();
    assert_eq!(taken.dirty_nodes, replace_update.dirty_nodes);
    assert!(tree.dirty_refs().is_empty());

    // insert_page(500, ...) marks <= 5 nodes dirty on a 1,000-page tree.
    let insert_res = tree.insert_page(500, &mut alloc).unwrap();
    assert!(
        insert_res.update.dirty_nodes.len() <= 5,
        "expected <= 5 dirty nodes on insert_page(500), got {}",
        insert_res.update.dirty_nodes.len()
    );
    assert_eq!(tree.dirty_refs().len(), insert_res.update.dirty_nodes.len());
    assert_eq!(tree.page_count(), 1_001);
    assert_eq!(tree.page(500).unwrap().obj_ref, insert_res.leaf.obj_ref);
    assert_eq!(tree.page(501).unwrap().content_ref, new_content);
    tree.verify_invariants().unwrap();
    tree.clear_dirty();

    // remove_page(500) preserves exact /Count and /Parent invariants across all ancestors.
    let remove_res = tree.remove_page(500).unwrap();
    assert_eq!(remove_res.removed_leaf.obj_ref, insert_res.leaf.obj_ref);
    assert_eq!(tree.page_count(), 1_000);
    tree.verify_invariants().unwrap();

    let after_snapshot: Vec<(Ref, Ref)> = tree
        .leaves()
        .into_iter()
        .map(|l| (l.obj_ref, l.content_ref))
        .collect();
    for i in 0..1_000 {
        let expected_content = if i == 500 {
            new_content
        } else {
            expected_snapshot[i].1
        };
        assert_eq!(after_snapshot[i].0, expected_snapshot[i].0);
        assert_eq!(after_snapshot[i].1, expected_content);
    }
}

#[test]
fn balanced_tree_edge_cases_and_errors() {
    let mut alloc = ObjIdAllocator::new();

    assert_eq!(
        BalancedPageTree::build_initial(0, &mut alloc),
        Err(PdfError::EmptyDocument)
    );
    assert_eq!(
        BranchingFactor::new(1, 4),
        Err(PdfError::InvalidBranchingFactor {
            min_children: 1,
            max_children: 4
        })
    );
    assert_eq!(
        BranchingFactor::new(4, 7),
        Err(PdfError::InvalidBranchingFactor {
            min_children: 4,
            max_children: 7
        })
    );

    let blank = BalancedPageTree::build_initial_or_blank(0, &mut alloc).unwrap();
    assert_eq!(blank.page_count(), 1);
    blank.verify_invariants().unwrap();

    let mut single = BalancedPageTree::build_initial(1, &mut alloc).unwrap();
    single.verify_invariants().unwrap();
    single.clear_dirty();

    assert_eq!(single.remove_page(0), Err(PdfError::EmptyDocument));
    assert_eq!(
        single.replace_page_content(1, Ref::new(999)),
        Err(PdfError::PageIndexOutOfBounds {
            page_index: 1,
            page_count: 1
        })
    );
    assert_eq!(
        single.insert_page(2, &mut alloc),
        Err(PdfError::PageIndexOutOfBounds {
            page_index: 2,
            page_count: 1
        })
    );
    assert_eq!(
        single.remove_page(1),
        Err(PdfError::PageIndexOutOfBounds {
            page_index: 1,
            page_count: 1
        })
    );

    let c = alloc.alloc().unwrap();
    let upd = single.replace_page_content(0, c).unwrap();
    assert_eq!(upd.dirty_nodes.len(), 1);
    assert!(single.dirty_branches().is_empty());
}

// ---------------------------------------------------------------------------
// 3. Randomized tree stress tests (T05 AC #2)
// ---------------------------------------------------------------------------

fn run_randomized_tree_stress(factor: BranchingFactor, initial_pages: usize, seed: u64) {
    let mut alloc = ObjIdAllocator::new();
    let mut tree =
        BalancedPageTree::build_initial_with_factor(initial_pages, factor, &mut alloc).unwrap();
    tree.verify_invariants().unwrap();
    tree.clear_dirty();

    let mut reference: Vec<(Ref, Ref)> = tree
        .leaves()
        .into_iter()
        .map(|l| (l.obj_ref, l.content_ref))
        .collect();

    let mut rng = Rng(seed);
    let mut saw_root_split = false;
    let mut saw_root_collapse = false;

    for step in 0..500usize {
        let op = rng.gen_range(3);
        let prev_root = tree.root_ref();
        let prev_depth = tree.depth();

        let update = match op {
            // Insert
            0 => {
                let idx = rng.gen_range(reference.len() + 1);
                let res = tree.insert_page(idx, &mut alloc).unwrap();
                reference.insert(idx, (res.leaf.obj_ref, res.leaf.content_ref));
                if tree.depth() > prev_depth {
                    assert!(res.update.root_changed);
                    assert_ne!(tree.root_ref(), prev_root);
                    saw_root_split = true;
                }
                res.update
            }
            // Replace
            1 => {
                let idx = rng.gen_range(reference.len());
                let new_content = alloc.alloc().unwrap();
                let upd = tree.replace_page_content(idx, new_content).unwrap();
                reference[idx].1 = new_content;
                assert_eq!(
                    upd.dirty_nodes.len(),
                    1,
                    "step {step}: replace must dirty 1 leaf"
                );
                assert!(tree.dirty_branches().is_empty());
                assert!(!upd.root_changed);
                upd
            }
            // Remove (keep at least 1 page per ISO 32000-2 §7.7.3)
            _ if reference.len() > 1 => {
                let idx = rng.gen_range(reference.len());
                let res = tree.remove_page(idx).unwrap();
                let expected = reference.remove(idx);
                assert_eq!(res.removed_leaf.obj_ref, expected.0);
                if tree.depth() < prev_depth {
                    assert!(res.update.root_changed);
                    assert_ne!(tree.root_ref(), prev_root);
                    saw_root_collapse = true;
                }
                res.update
            }
            _ => {
                let idx = rng.gen_range(reference.len() + 1);
                let res = tree.insert_page(idx, &mut alloc).unwrap();
                reference.insert(idx, (res.leaf.obj_ref, res.leaf.content_ref));
                res.update
            }
        };

        // Every invariant must hold after EVERY single mutation.
        tree.verify_invariants()
            .unwrap_or_else(|e| panic!("step {step} invariant failure: {e}"));

        // Exact page order and content refs must match the reference Vec.
        let actual: Vec<(Ref, Ref)> = tree
            .leaves()
            .into_iter()
            .map(|l| (l.obj_ref, l.content_ref))
            .collect();
        assert_eq!(actual, reference, "step {step}: leaf order mismatch");

        // Dirty refs returned by update must match the live tree's dirty set exactly.
        let reported: BTreeSet<Ref> = update.dirty_nodes.iter().copied().collect();
        let live_dirty: BTreeSet<Ref> = tree.dirty_refs().into_iter().collect();
        assert_eq!(reported, live_dirty, "step {step}: dirty set mismatch");

        tree.clear_dirty();
        assert!(tree.dirty_refs().is_empty());
    }

    if factor.max_children == 4 {
        assert!(
            saw_root_split || saw_root_collapse,
            "tight branching factor stress test should exercise root restructuring"
        );
    }
}

#[test]
fn randomized_tree_stress_default_and_tight_factors() {
    run_randomized_tree_stress(BranchingFactor::default(), 50, 0xCAFE_BABE_1234_5678);
    run_randomized_tree_stress(
        BranchingFactor::new(2, 4).unwrap(),
        4,
        0xDEAD_BEEF_9876_5432,
    );
}

// ---------------------------------------------------------------------------
// 4. Font & Image deduplication, metrics, glyph tracking & error handling (AC #3)
// ---------------------------------------------------------------------------

#[test]
fn font_and_image_deduplication_across_20_pages_and_10_revisions() {
    let font_bytes = TtfBuilder::sample_with_unicode(2000).build();
    let font_hash = ContentHash::hash_bytes(&font_bytes);
    let image_bytes = b"fake-png-payload-for-dedup-test";
    let image_hash = ContentHash::hash_bytes(image_bytes);

    let mut scene_resources = ResourceRegistry::new();
    let font_id_a = scene_resources
        .register_font(FontDescriptor {
            family_name: "HLX Test".to_string(),
            postscript_name: "HLXTest-Regular".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 2000,
        })
        .unwrap();
    // Register a second FontId with different family label but identical ContentHash.
    let font_id_b = scene_resources
        .register_font(FontDescriptor {
            family_name: "HLX Test Alias".to_string(),
            postscript_name: "HLXTest-Regular".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: font_hash,
            units_per_em: 2000,
        })
        .unwrap();
    assert_ne!(font_id_a, font_id_b);

    let img_id_a = scene_resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(100.0, 50.0).unwrap(),
            content_hash: image_hash,
        })
        .unwrap();
    // Distinct ImageId with identical ContentHash (different size metadata).
    let img_id_b = scene_resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(200.0, 100.0).unwrap(),
            content_hash: image_hash,
        })
        .unwrap();
    assert_ne!(img_id_a, img_id_b);

    let mut alloc = ObjIdAllocator::new();
    let mut font_reg = LiveFontRegistry::new();
    let mut img_reg = LiveImageRegistry::new();

    // First registration allocates refs exactly once.
    let font_refs = font_reg
        .register_from_scene(font_id_a, &scene_resources, &font_bytes, &mut alloc)
        .unwrap()
        .refs;
    let img_ref = img_reg
        .register_from_scene(img_id_a, &scene_resources, false, &mut alloc)
        .unwrap()
        .xobject_ref;

    let alloc_after_first = alloc.next_id();
    assert_eq!(alloc_after_first, 1 + REFS_PER_LIVE_FONT as i32 + 1);
    assert_eq!(font_reg.len(), 1);
    assert_eq!(img_reg.len(), 1);
    assert_eq!(font_reg.pending_fonts().len(), 1);
    assert_eq!(img_reg.pending_images().len(), 1);

    // Emit Revision 0.
    font_reg.mark_all_emitted();
    img_reg.mark_all_emitted();
    assert!(font_reg.pending_fonts().is_empty());
    assert!(img_reg.pending_images().is_empty());

    // Reference the same font and image across 20 pages and 10 simulated revisions.
    for _rev in 1..=10usize {
        for page in 0..20usize {
            let fid = if page % 2 == 0 { font_id_a } else { font_id_b };
            let iid = if page % 2 == 0 { img_id_a } else { img_id_b };
            let fr = font_reg
                .register_from_scene(fid, &scene_resources, &font_bytes, &mut alloc)
                .unwrap()
                .refs;
            let ir = img_reg
                .register_from_scene(iid, &scene_resources, false, &mut alloc)
                .unwrap()
                .xobject_ref;
            assert_eq!(fr, font_refs);
            assert_eq!(ir, img_ref);
        }
        // Zero new allocations and zero pending re-emissions across all 10 revisions.
        assert_eq!(alloc.next_id(), alloc_after_first);
        assert!(font_reg.pending_fonts().is_empty());
        assert!(img_reg.pending_images().is_empty());
    }

    assert_eq!(LiveFontRegistry::pdf_resource_name(font_id_a), "F0");
    assert_eq!(LiveImageRegistry::pdf_resource_name(img_id_a), "Im0");
}

#[test]
fn font_metrics_w_array_and_tounicode_cmap_extraction() {
    let mut builder = TtfBuilder::sample_with_unicode(2000);
    builder.italic_angle_deg = -12;
    builder.is_fixed_pitch = false;
    builder.postscript_name = "HLX Math (Test)/1".to_string();
    let bytes = builder.build();

    let mut alloc = ObjIdAllocator::new();
    let mut reg = LiveFontRegistry::new();
    let resource = hlx_scene::FontResource {
        id: FontId::from_raw(0),
        family_name: "HLX Math".to_string(),
        postscript_name: "HLX Math".to_string(),
        style: FontStyle::Italic,
        weight: 700,
        content_hash: ContentHash::hash_bytes(&bytes),
        units_per_em: 2000,
    };

    let entry = reg.register_font(&resource, &bytes, &mut alloc).unwrap();
    let metrics = &entry.metrics;
    assert_eq!(metrics.format, FontProgramFormat::TrueType);
    assert_eq!(metrics.units_per_em, 2000);
    assert_eq!(metrics.postscript_name, "HLXMathTest1");
    assert_eq!(metrics.ascent, 800);
    assert_eq!(metrics.descent, -200);
    assert_eq!(metrics.cap_height, 700);
    assert_eq!(metrics.font_bbox, [-50, -200, 700, 800]);
    assert_eq!(metrics.italic_angle, -12.0);
    assert_eq!(metrics.flags & 4, 4); // Symbolic
    assert_eq!(metrics.flags & 64, 64); // Italic
    assert_eq!(
        metrics.glyph_widths,
        vec![500, 600, 650, 550, 500, 500, 500, 400, 400]
    );
    assert_eq!(metrics.default_width, 500);

    let w_entries = metrics.compact_w_array();
    assert_eq!(
        w_entries,
        vec![
            CidWidthEntry::List {
                start_cid: 1,
                widths: vec![600, 650, 550],
            },
            CidWidthEntry::List {
                start_cid: 7,
                widths: vec![400, 400],
            },
        ]
    );

    // Unicode cmap includes ASCII, Greek lambda, and SMP math italic 'a' (U+1D44E).
    assert_eq!(metrics.gid_to_unicode.get(&1), Some(&'A'));
    assert_eq!(metrics.gid_to_unicode.get(&2), Some(&'B'));
    assert_eq!(metrics.gid_to_unicode.get(&3), Some(&'λ'));
    assert_eq!(metrics.gid_to_unicode.get(&4), Some(&'\u{1D44E}'));

    let cmap = metrics.build_tounicode_cmap();
    assert!(cmap.contains("begincodespacerange\n<0000> <FFFF>\nendcodespacerange"));
    assert!(cmap.contains("<0001> <0041>"));
    assert!(cmap.contains("<0003> <03BB>"));
    // UTF-16BE surrogate pair for U+1D44E: D835 DC4E
    assert!(cmap.contains("<0004> <D835DC4E>"));
}

#[test]
fn per_page_glyph_and_image_usage_updates_on_replace_and_remove() {
    let mut resources = ResourceRegistry::new();
    let f0 = resources
        .register_font(FontDescriptor {
            family_name: "Test".to_string(),
            postscript_name: "Test-Regular".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"font-0"),
            units_per_em: 1000,
        })
        .unwrap();
    let im0 = resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(10.0, 10.0).unwrap(),
            content_hash: ContentHash::hash_bytes(b"img-0"),
        })
        .unwrap();

    let make_page = |idx: u32, gids: &[u32], include_img: bool| -> PageScene {
        let glyphs: Vec<PositionedGlyph> = gids
            .iter()
            .map(|&gid| PositionedGlyph {
                glyph_id: gid,
                x_advance: 5.0,
                x_offset: 0.0,
                y_offset: 0.0,
                unicode_cluster: "x".to_string(),
            })
            .collect();
        let text_item = SceneItem::new(
            ItemId::from_raw(1),
            Rect::new(0.0, 0.0, 20.0, 10.0).unwrap(),
            SpanId::from_raw(1),
            None,
            SceneKind::GlyphRun(GlyphRun {
                font: f0,
                font_size_pt: 10.0,
                color: Color::BLACK,
                origin: Point::new(0.0, 10.0).unwrap(),
                glyphs,
            }),
        )
        .unwrap();
        let mut children = vec![text_item];
        if include_img {
            children.push(
                SceneItem::new(
                    ItemId::from_raw(2),
                    Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
                    SpanId::from_raw(2),
                    None,
                    SceneKind::Image(ImageItem {
                        image_id: im0,
                        dest_rect: Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
                        transform: Transform2D::IDENTITY,
                    }),
                )
                .unwrap(),
            );
        }
        let group = SceneItem::group(
            ItemId::from_raw(3),
            SpanId::from_raw(3),
            None,
            GroupItem {
                transform: Transform2D::IDENTITY,
                clip: None,
                clip_rule: hlx_scene::FillRule::NonZero,
                opacity: 1.0,
                compositing: Default::default(),
                children,
            },
        )
        .unwrap();
        PageScene::new(
            idx,
            Size::new(612.0, 792.0).unwrap(),
            vec![group],
            &resources,
        )
        .unwrap()
    };

    let mut font_reg = LiveFontRegistry::new();
    let mut img_reg = LiveImageRegistry::new();

    let p1_ref = Ref::new(10);
    let p2_ref = Ref::new(11);
    font_reg
        .record_page_usage(p1_ref, &make_page(0, &[1, 2, 3], true))
        .unwrap();
    font_reg
        .record_page_usage(p2_ref, &make_page(1, &[2, 4], false))
        .unwrap();
    img_reg
        .record_page_usage(p1_ref, &make_page(0, &[1, 2, 3], true))
        .unwrap();
    img_reg
        .record_page_usage(p2_ref, &make_page(1, &[2, 4], false))
        .unwrap();

    assert_eq!(font_reg.used_glyphs(f0), BTreeSet::from([1, 2, 3, 4]));
    assert_eq!(img_reg.used_images(), BTreeSet::from([im0]));

    // Replacing page 1 drops exclusive glyphs 1 and 3 and adds 5.
    font_reg
        .record_page_usage(p1_ref, &make_page(0, &[2, 5], false))
        .unwrap();
    img_reg
        .record_page_usage(p1_ref, &make_page(0, &[2, 5], false))
        .unwrap();
    assert_eq!(font_reg.used_glyphs(f0), BTreeSet::from([2, 4, 5]));
    assert!(img_reg.used_images().is_empty());

    // Removing page 2 keeps glyph 2 and 5 from page 1, drops exclusive glyph 4.
    font_reg.remove_page_usage(p2_ref);
    assert_eq!(font_reg.used_glyphs(f0), BTreeSet::from([2, 5]));

    // Removing page 1 empties usage completely.
    font_reg.remove_page_usage(p1_ref);
    assert!(font_reg.used_glyphs(f0).is_empty());
    assert!(font_reg.all_used_glyphs().is_empty());

    // Direct map recording also updates ref-counts accurately.
    let mut map = BTreeMap::new();
    map.insert(f0, BTreeSet::from([9, 10]));
    font_reg.record_page_glyphs(p1_ref, map);
    assert_eq!(font_reg.used_glyphs(f0), BTreeSet::from([9, 10]));
}

#[test]
fn malformed_fonts_return_invalid_font_without_consuming_object_ids() {
    let mut zero_upem = TtfBuilder::sample_with_unicode(0).build();
    // Keep bytes deterministic.
    let _ = &mut zero_upem;

    let mut no_glyf = TtfBuilder::sample_with_unicode(1000);
    no_glyf.include_glyf = false;
    let no_glyf_bytes = no_glyf.build();

    let valid_sample = TtfBuilder::sample_with_unicode(1000).build();
    let truncated = valid_sample[..24].to_vec();

    let cases: [(&str, &[u8]); 5] = [
        ("empty", &[]),
        ("garbage", b"not a valid font file at all"),
        ("truncated", &truncated),
        ("zero_units_per_em", &zero_upem),
        ("missing_outlines", &no_glyf_bytes),
    ];

    let mut alloc = ObjIdAllocator::new();
    let mut reg = LiveFontRegistry::new();

    for (label, bytes) in cases {
        let resource = hlx_scene::FontResource {
            id: FontId::from_raw(1),
            family_name: label.to_string(),
            postscript_name: label.to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(bytes),
            units_per_em: 1000,
        };
        let err = reg
            .register_font(&resource, bytes, &mut alloc)
            .expect_err(&format!("expected InvalidFont for case {label}"));
        assert!(
            matches!(err, PdfError::InvalidFont { font_id: Some(id), .. } if id == FontId::from_raw(1)),
            "unexpected error for {label}: {err:?}"
        );
        // Allocator must remain untouched after every failed registration.
        assert_eq!(alloc.next_id(), 1, "case {label} leaked an object ID");
        assert!(reg.is_empty());
    }
}
