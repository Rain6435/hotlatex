#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::thread;

use hlx_span::{
    ByteRange, FileId, LineCol, LineIndex, SpanError, SpanId, SpanNodeInput, SpanTable,
};

#[test]
fn span_id_packing_and_validation() {
    assert!(SpanId::DETACHED.is_detached());
    assert_eq!(SpanId::DETACHED.file_id(), None);
    assert_eq!(SpanId::DETACHED.node_number(), 0);
    assert_eq!(SpanId::DETACHED.into_raw(), 0);

    let file = FileId::from_raw(SpanId::MAX_FILE_ID);
    let max = SpanId::new(file, SpanId::MAX_NODE_NUMBER).unwrap();
    assert!(!max.is_detached());
    assert_eq!(max.file_id(), Some(file));
    assert_eq!(max.node_number(), SpanId::MAX_NODE_NUMBER);
    assert_eq!(SpanId::from_raw(max.into_raw()), max);

    let min = SpanId::new(FileId::from_raw(1), SpanId::MIN_NODE_NUMBER).unwrap();
    let mid = SpanId::new(FileId::from_raw(1), 42).unwrap();
    assert!(SpanId::DETACHED < min);
    assert!(min < mid);

    assert!(matches!(
        SpanId::new(FileId::from_raw(SpanId::MAX_FILE_ID + 1), 1),
        Err(SpanError::FileIdOutOfRange { .. })
    ));
    assert!(matches!(
        SpanId::new(FileId::from_raw(1), 0),
        Err(SpanError::NodeNumberOutOfRange { .. })
    ));
    assert!(matches!(
        SpanId::new(FileId::from_raw(1), SpanId::MAX_NODE_NUMBER + 1),
        Err(SpanError::NodeNumberOutOfRange { .. })
    ));
}

#[test]
fn stability_1000_node_flat_document() {
    let file = FileId::from_raw(1);
    let ranges: Vec<ByteRange> = (0..1000)
        .map(|i| ByteRange::new(i * 20, i * 20 + 20).unwrap())
        .collect();
    let mut table = SpanTable::from_ranges(file, &ranges).unwrap();
    let before: Vec<(SpanId, ByteRange)> = table
        .entries()
        .iter()
        .map(|e| (e.span_id, e.range))
        .collect();

    // Insert 50 characters inside node #5 and replace only node #5's subtree with 3 nodes.
    let target = before[5].0;
    let new_node5 = SpanNodeInput::branch(
        ByteRange::new(100, 170).unwrap(),
        vec![
            SpanNodeInput::leaf(ByteRange::new(100, 130).unwrap()),
            SpanNodeInput::leaf(ByteRange::new(130, 170).unwrap()),
        ],
    );
    let res = table
        .replace_subtree(target, new_node5, 110..110, 50)
        .unwrap();

    assert!(!res.respaced);
    assert!(res.remapped.is_empty());
    assert_eq!(res.allocated.len(), 3);

    // Nodes #0..#4 retain exact SpanIds and exact ByteRanges.
    for &(id, old_range) in &before[..5] {
        assert_eq!(table.range(id), Some(old_range));
    }

    // 100% of SpanIds for nodes #6..#1000 remain bit-for-bit identical and shift by +50.
    for &(id, old_range) in &before[6..] {
        let new_range = table.range(id).expect("unchanged node must stay present");
        assert_eq!(new_range.start, old_range.start + 50);
        assert_eq!(new_range.end, old_range.end + 50);
    }

    assert_strict_monotonic_and_valid_parents(&table);
}

#[test]
fn stability_1000_node_nested_document() {
    let file = FileId::from_raw(2);
    let children: Vec<SpanNodeInput> = (0..1000)
        .map(|i| SpanNodeInput::leaf(ByteRange::new(i * 10, i * 10 + 10).unwrap()))
        .collect();
    let root = SpanNodeInput::branch(ByteRange::new(0, 10_000).unwrap(), children);
    let mut table = SpanTable::from_tree(file, &[root]).unwrap();
    let before: Vec<(SpanId, ByteRange)> = table
        .entries()
        .iter()
        .map(|e| (e.span_id, e.range))
        .collect();
    let root_id = before[0].0;
    let node5_id = before[6].0; // index 0 is root, index 1..=1000 are children #0..#999

    let replacement = SpanNodeInput::branch(
        ByteRange::new(50, 110).unwrap(),
        vec![SpanNodeInput::leaf(ByteRange::new(55, 105).unwrap())],
    );
    let res = table
        .replace_subtree(node5_id, replacement, 52..52, 50)
        .unwrap();

    assert!(!res.respaced);
    assert!(res.remapped.is_empty());
    assert_eq!(
        table.range(root_id),
        Some(ByteRange::new(0, 10_050).unwrap())
    );

    for &(id, old_range) in &before[7..] {
        assert_eq!(
            table.range(id),
            Some(ByteRange::new(old_range.start + 50, old_range.end + 50).unwrap())
        );
    }
    assert_strict_monotonic_and_valid_parents(&table);
}

#[test]
fn gap_exhaustion_triggers_local_respacing_with_monotonicity() {
    // 1. Minimal 2-node table: repeatedly insert directly after the left anchor until gap exhausts.
    let file = FileId::from_raw(3);
    let mut small = SpanTable::from_ranges(
        file,
        &[
            ByteRange::new(0, 10).unwrap(),
            ByteRange::new(10, 20).unwrap(),
        ],
    )
    .unwrap();
    let mut left_id = small.entries()[0].span_id;
    let mut saw_respace = false;

    for i in 0..100 {
        let (_, right_opt) = small.nearest_neighbors(left_id).unwrap();
        let right_id = right_opt.expect("right neighbor must exist");
        let node = SpanNodeInput::leaf(ByteRange::new(10 + i, 11 + i).unwrap());
        let res = small
            .insert_between(Some(left_id), Some(right_id), &[node], None)
            .unwrap();
        if res.respaced {
            saw_respace = true;
            assert!(!res.remapped.is_empty());
            if let Some(&(_, new_left)) = res.remapped.iter().find(|&&(old, _)| old == left_id) {
                left_id = new_left;
            }
        }
        assert_strict_monotonic_and_valid_parents(&small);
    }
    assert!(
        saw_respace,
        "expected gap exhaustion to trigger local re-spacing"
    );
    assert_eq!(small.len(), 102);

    // 2. 500-node table: gap exhaustion stays local so distant nodes remain untouched.
    let ranges: Vec<ByteRange> = (0..500)
        .map(|i| ByteRange::new(i * 10, i * 10 + 10).unwrap())
        .collect();
    let mut big = SpanTable::from_ranges(file, &ranges).unwrap();
    let mut anchor = big.entries()[250].span_id;
    let tail_ids: Vec<SpanId> = big.entries()[450..].iter().map(|e| e.span_id).collect();
    let head_ids: Vec<SpanId> = big.entries()[..50].iter().map(|e| e.span_id).collect();
    let mut big_saw_respace = false;

    for i in 0..100 {
        let (_, right_opt) = big.nearest_neighbors(anchor).unwrap();
        let node = SpanNodeInput::leaf(ByteRange::new(2500 + i, 2501 + i).unwrap());
        let res = big
            .insert_between(Some(anchor), right_opt, &[node], None)
            .unwrap();
        if res.respaced {
            big_saw_respace = true;
            if let Some(&(_, new_anchor)) = res.remapped.iter().find(|&&(old, _)| old == anchor) {
                anchor = new_anchor;
            }
        }
        assert_strict_monotonic_and_valid_parents(&big);
    }
    assert!(big_saw_respace);
    for id in head_ids.into_iter().chain(tail_ids) {
        assert!(big.get(id).is_some(), "distant node should not be remapped");
    }
}

#[test]
fn span_table_queries_and_snapshot_isolation() {
    let file = FileId::from_raw(4);
    let inner_leaf = SpanNodeInput::leaf(ByteRange::new(5, 10).unwrap());
    let outer = SpanNodeInput::branch(
        ByteRange::new(0, 20).unwrap(),
        vec![SpanNodeInput::branch(
            ByteRange::new(2, 15).unwrap(),
            vec![inner_leaf],
        )],
    );
    let mut table = SpanTable::from_tree(file, &[outer]).unwrap();
    let root_id = table.entries()[0].span_id;
    let mid_id = table.entries()[1].span_id;
    let leaf_id = table.entries()[2].span_id;

    assert_eq!(table.enclosing_span(0), Some(root_id));
    assert_eq!(table.enclosing_span(3), Some(mid_id));
    assert_eq!(table.enclosing_span(7), Some(leaf_id));
    assert_eq!(table.enclosing_span(99), None);
    assert_eq!(table.ancestors(leaf_id).unwrap(), vec![mid_id, root_id]);
    assert_eq!(
        table.spans_overlapping(6..8),
        vec![root_id, mid_id, leaf_id]
    );

    let snap = table.snapshot();
    let handle = thread::spawn(move || {
        assert_eq!(snap.len(), 3);
        assert_eq!(snap.range(leaf_id), Some(ByteRange::new(5, 10).unwrap()));
    });

    let removed = table.remove_subtree(mid_id).unwrap();
    assert_eq!(removed, vec![mid_id, leaf_id]);
    assert_eq!(table.len(), 1);
    handle.join().unwrap();
}

#[test]
fn line_index_utf8_utf16_crlf_empty_and_eof_round_trip() {
    // Empty file.
    let empty = LineIndex::new("");
    assert!(empty.is_empty());
    assert_eq!(empty.line_count(), 1);
    let eof = empty.offset_to_line_col(0).unwrap();
    assert_eq!(
        eof,
        LineCol {
            line: 0,
            col_utf8: 0,
            col_utf16: 0
        }
    );
    assert_eq!(empty.line_col_utf8_to_offset(0, 0).unwrap(), 0);
    assert_eq!(empty.line_col_utf16_to_offset(0, 0).unwrap(), 0);

    // Mixed ASCII, 2-byte (é, α), 3-byte (中, ∑), 4-byte (😀, 𝕏), LF, and CRLF.
    let text = "hi é α\r\n中∑ 😀𝕏!\nlast\r\n";
    let index = LineIndex::new(text);
    assert_eq!(index.line_count(), 4);
    assert_round_trip_against_ground_truth(&index, text);

    // EOF specifically.
    let eof_lc = index.offset_to_line_col(text.len()).unwrap();
    assert_eq!(
        eof_lc,
        LineCol {
            line: 3,
            col_utf8: 0,
            col_utf16: 0
        }
    );
    assert_eq!(
        index
            .source_location(FileId::from_raw(7), text.len())
            .unwrap()
            .file_id,
        FileId::from_raw(7)
    );

    // Mid-UTF-8 byte offset rejected.
    let emoji_offset = text.find('😀').unwrap();
    assert!(matches!(
        index.offset_to_line_col(emoji_offset + 1),
        Err(SpanError::InvalidUtf8Boundary { .. })
    ));

    // Mid-surrogate UTF-16 column rejected.
    let emoji_lc = index.offset_to_line_col(emoji_offset).unwrap();
    assert!(matches!(
        index.line_col_utf16_to_offset(emoji_lc.line, emoji_lc.col_utf16 + 1),
        Err(SpanError::InvalidUtf16Boundary { .. })
    ));

    // Out-of-bounds queries rejected cleanly.
    assert!(matches!(
        index.offset_to_line_col(text.len() + 1),
        Err(SpanError::OffsetOutOfBounds { .. })
    ));
    assert!(matches!(
        index.line_col_utf8_to_offset(99, 0),
        Err(SpanError::LineOutOfBounds { .. })
    ));
    assert!(matches!(
        index.line_col_utf16_to_offset(0, 999),
        Err(SpanError::ColumnOutOfBounds { .. })
    ));
}

#[test]
fn line_index_incremental_edits_match_full_rebuild_property() {
    let mut text = String::from("hello\r\nαβγ😀\n世界∑𝕏\r\nend");
    let mut index = LineIndex::new(&text);
    let snap_initial = index.snapshot();
    let initial_text = text.clone();

    let snippets = [
        "",
        "abc",
        "\n",
        "\r\n",
        "😀",
        "中\n𝕏",
        "a\r\nb😀\nc",
        "αβ",
        "∑",
    ];

    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..250 {
        let boundaries: Vec<usize> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect();
        let a = (next_u64() as usize) % boundaries.len();
        let b = (next_u64() as usize) % boundaries.len();
        let start = boundaries[a.min(b)];
        let end = boundaries[a.max(b)];
        let replacement = snippets[(next_u64() as usize) % snippets.len()];

        index.apply_edit(start..end, replacement).unwrap();
        text.replace_range(start..end, replacement);

        assert_eq!(index.len(), text.len());
        assert_round_trip_against_ground_truth(&index, &text);
    }

    // Earlier snapshot must remain untouched.
    assert_round_trip_against_ground_truth(&snap_initial, &initial_text);
}

fn assert_strict_monotonic_and_valid_parents(table: &SpanTable) {
    let entries = table.entries();
    for pair in entries.windows(2) {
        assert!(
            pair[0].span_id < pair[1].span_id,
            "SpanIds not strictly monotonic: {:?} >= {:?}",
            pair[0].span_id,
            pair[1].span_id
        );
    }
    for entry in entries {
        assert_eq!(entry.span_id.file_id(), Some(table.file_id()));
        assert_eq!(table.get(entry.span_id), Some(entry));
        if let Some(parent_id) = entry.parent {
            let parent = table
                .get(parent_id)
                .expect("parent SpanId must resolve to an existing entry");
            assert_eq!(parent.depth + 1, entry.depth);
            assert!(parent.span_id < entry.span_id);
        } else {
            assert_eq!(entry.depth, 0);
        }
    }
}

fn assert_round_trip_against_ground_truth(index: &LineIndex, text: &str) {
    let mut expected_line: u32 = 0;
    let mut line_start: usize = 0;

    for (offset, ch) in text.char_indices() {
        let prefix = &text[line_start..offset];
        let expected_col_utf8 = prefix.len() as u32;
        let expected_col_utf16 = prefix.encode_utf16().count() as u32;

        let got = index.offset_to_line_col(offset).unwrap();
        assert_eq!(
            got,
            LineCol {
                line: expected_line,
                col_utf8: expected_col_utf8,
                col_utf16: expected_col_utf16,
            },
            "mismatch at offset {offset} in {text:?}"
        );
        assert_eq!(
            index
                .line_col_utf8_to_offset(got.line, got.col_utf8)
                .unwrap(),
            offset
        );
        assert_eq!(
            index
                .line_col_utf16_to_offset(got.line, got.col_utf16)
                .unwrap(),
            offset
        );

        if ch == '\n' {
            expected_line += 1;
            line_start = offset + 1;
        }
    }

    // EOF check.
    let eof_prefix = &text[line_start..];
    let expected_eof = LineCol {
        line: expected_line,
        col_utf8: eof_prefix.len() as u32,
        col_utf16: eof_prefix.encode_utf16().count() as u32,
    };
    let got_eof = index.offset_to_line_col(text.len()).unwrap();
    assert_eq!(got_eof, expected_eof);
    assert_eq!(
        index
            .line_col_utf8_to_offset(got_eof.line, got_eof.col_utf8)
            .unwrap(),
        text.len()
    );
    assert_eq!(
        index
            .line_col_utf16_to_offset(got_eof.line, got_eof.col_utf16)
            .unwrap(),
        text.len()
    );
}

#[test]
fn offsets_of_other_encodings_count_bytes() {
    let index = LineIndex::from_bytes(b"a\xe9\xe8\nb\xff c");
    assert_eq!((index.len(), index.line_count()), (8, 2));
    let location = index.offset_to_line_col(6).unwrap();
    assert_eq!((location.line, location.col_utf8), (1, 2));
    assert_eq!(index.line_col_utf8_to_offset(1, 0).unwrap(), 4);

    let text = "é\n𝛼";
    let index = LineIndex::from_bytes(text.as_bytes());
    assert_eq!(index.offset_to_line_col(7).unwrap().col_utf16, 2);
}
