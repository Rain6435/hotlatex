//! Pure, deterministic logarithmic snapshot eviction policy.
//!
//! Preserves the Preamble Snapshot permanently (until preamble invalidation) and retains $O(\log N)$
//! body snapshots densely near the active editing frontier and sparsely near the document start.

/// Selects the index of a body snapshot to evict when `body_pages.len()` exceeds the body
/// budget derived from `max_snapshots`.
///
/// `body_pages` must be sorted in ascending order of pages completed. The newest body snapshot
/// (`body_pages.len() - 1`) is never evicted so incremental edits near the document tip always
/// have a close rollback point.
///
/// Returns `None` if no eviction is required.
#[must_use]
pub fn select_eviction_victim(
    body_pages: &[u32],
    max_snapshots: usize,
    has_preamble: bool,
) -> Option<usize> {
    let preamble_reserve = usize::from(has_preamble);
    let body_budget = max_snapshots.saturating_sub(preamble_reserve);
    if body_pages.len() <= body_budget || body_pages.len() <= 1 {
        return None;
    }

    let last_idx = body_pages.len() - 1;
    let tip_page = u128::from(body_pages[last_idx]);

    // Minimize score = gap_if_removed / (distance_from_tip + 1) using exact u128
    // cross-multiplication so snapshots near the tip are kept denser than older ones.
    let mut best_idx = 0usize;
    let mut best_num = 0u128;
    let mut best_den = 1u128;

    for idx in 0..last_idx {
        let prev_page = if idx == 0 {
            0u128
        } else {
            u128::from(body_pages[idx - 1])
        };
        let next_page = u128::from(body_pages[idx + 1]);
        let cur_page = u128::from(body_pages[idx]);

        let gap_if_removed = next_page.saturating_sub(prev_page).max(1);
        let dist_from_tip = tip_page.saturating_sub(cur_page).saturating_add(1);

        if idx == 0 {
            best_idx = 0;
            best_num = gap_if_removed;
            best_den = dist_from_tip;
            continue;
        }

        // Compare gap_if_removed / dist_from_tip < best_num / best_den.
        let lhs = gap_if_removed.saturating_mul(best_den);
        let rhs = best_num.saturating_mul(dist_from_tip);
        if lhs < rhs || (lhs == rhs && body_pages[idx] < body_pages[best_idx]) {
            best_idx = idx;
            best_num = gap_if_removed;
            best_den = dist_from_tip;
        }
    }

    Some(best_idx)
}
