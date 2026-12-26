use std::ops::Range;

/// Computes a minimal single-range UTF-8 edit transforming `old` into `new`.
///
/// Returns `None` if `old` and `new` are byte-identical. The returned byte range is guaranteed
/// to lie on valid UTF-8 character boundaries in `old`.
#[must_use]
pub fn compute_minimal_utf8_edit<'a>(old: &str, new: &'a str) -> Option<(Range<usize>, &'a str)> {
    if old == new {
        return None;
    }

    let mut prefix_bytes = 0usize;
    for ((old_idx, old_ch), (_, new_ch)) in old.char_indices().zip(new.char_indices()) {
        if old_ch != new_ch {
            break;
        }
        prefix_bytes = old_idx + old_ch.len_utf8();
    }

    let old_rem = &old[prefix_bytes..];
    let new_rem = &new[prefix_bytes..];

    let mut suffix_bytes = 0usize;
    for (old_ch, new_ch) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if old_ch != new_ch {
            break;
        }
        suffix_bytes += old_ch.len_utf8();
    }

    let old_end = old.len().saturating_sub(suffix_bytes);
    let new_end = new.len().saturating_sub(suffix_bytes);

    Some((prefix_bytes..old_end, &new[prefix_bytes..new_end]))
}

#[cfg(test)]
mod tests {
    use super::compute_minimal_utf8_edit;

    #[test]
    fn identical_strings_return_none() {
        assert_eq!(
            compute_minimal_utf8_edit("hello world", "hello world"),
            None
        );
        assert_eq!(compute_minimal_utf8_edit("", ""), None);
    }

    #[test]
    fn single_word_replacement() {
        let old = "Hello alpha world!";
        let new = "Hello beta world!";
        let (range, repl) = compute_minimal_utf8_edit(old, new).unwrap();
        // Both words share trailing 'a', so the minimal edit is "alph" -> "bet".
        assert_eq!(&old[range.clone()], "alph");
        assert_eq!(repl, "bet");

        let mut applied = old.to_owned();
        applied.replace_range(range, repl);
        assert_eq!(applied, new);
    }

    #[test]
    fn pure_insertion_and_deletion() {
        let old = "ab";
        let new = "aXYZb";
        let (range, repl) = compute_minimal_utf8_edit(old, new).unwrap();
        assert_eq!(range, 1..1);
        assert_eq!(repl, "XYZ");

        let (del_range, del_repl) = compute_minimal_utf8_edit(new, old).unwrap();
        assert_eq!(del_range, 1..4);
        assert_eq!(del_repl, "");
    }

    #[test]
    fn multibyte_unicode_boundaries_are_preserved() {
        let old = "Café résumé 😀 end";
        let new = "Café naïve 😀 end";
        let (range, repl) = compute_minimal_utf8_edit(old, new).unwrap();
        assert!(old.is_char_boundary(range.start));
        assert!(old.is_char_boundary(range.end));

        let mut applied = old.to_owned();
        applied.replace_range(range, repl);
        assert_eq!(applied, new);
    }
}
