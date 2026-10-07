//! Shared list paging. The session picker and the candidate menus page their
//! entries with the same movement, so one flip serves them all.

/// Turn one page through a list, like the session picker: the viewport flips a
/// page and the selection rides along on its screen row. When the flip would
/// leave that row without an entry, the selection takes the nearest one and the
/// viewport catches up the next time the list is drawn.
pub fn page(
    selected: usize,
    scroll: usize,
    rows: usize,
    count: usize,
    down: bool,
) -> (usize, usize) {
    let step = rows.max(1) as isize;
    let count = count as isize;
    let last = count.saturating_sub(1).max(0);
    // The row the selection sits on in the viewport.
    let offset = selected as isize - scroll as isize;
    let flipped = scroll as isize + if down { step } else { -step };
    let target = flipped + offset;
    if (0..count).contains(&target) {
        // The row still holds an entry after the flip: the view moves a page
        // and the selection rides along on the same row.
        let scroll = flipped.clamp(0, count.saturating_sub(rows as isize)) as usize;
        ((scroll as isize + offset).clamp(0, last) as usize, scroll)
    } else {
        // The flip would leave the row without an entry: take the nearest one.
        (target.clamp(0, last) as usize, scroll)
    }
}

/// Pull the viewport to keep the selection in view with minimum movement, then
/// park it on the last page. Lists call this on every draw, so a resize can
/// never leave the selection outside the viewport.
pub fn follow(selected: usize, scroll: usize, rows: usize, count: usize) -> usize {
    let scroll = if selected < scroll {
        selected
    } else if rows > 0 && selected >= scroll.saturating_add(rows) {
        selected + 1 - rows
    } else {
        scroll
    };
    scroll.min(count.saturating_sub(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_flips_the_view_and_keeps_the_selection_on_its_row() {
        // Thirty entries in ten rows; the selection starts on row zero.
        assert_eq!(page(0, 0, 10, 30, true), (10, 10));
        assert_eq!(page(10, 10, 10, 30, true), (20, 20));
        // The last page cannot flip a full page: the selection takes the last entry.
        assert_eq!(page(20, 20, 10, 30, true), (29, 20));
        // Back up, the selection rides along on row nine.
        assert_eq!(page(29, 20, 10, 30, false), (19, 10));
        assert_eq!(page(19, 10, 10, 30, false), (9, 0));
        assert_eq!(page(9, 0, 10, 30, false), (0, 0));
    }

    #[test]
    fn paging_short_lists_and_empty_lists_park_on_the_nearest_entry() {
        assert_eq!(page(0, 0, 7, 7, true), (6, 0));
        assert_eq!(page(6, 0, 7, 7, false), (0, 0));
        // An unknown viewport still moves one entry per flip.
        assert_eq!(page(0, 0, 0, 3, true), (1, 1));
        assert_eq!(page(5, 5, 10, 0, true), (0, 5));
    }

    #[test]
    fn follow_moves_the_viewport_only_as_far_as_needed() {
        assert_eq!(follow(5, 0, 10, 30), 0);
        assert_eq!(follow(10, 0, 10, 30), 1);
        assert_eq!(follow(0, 10, 10, 30), 0);
        assert_eq!(follow(29, 0, 10, 30), 20);
        // Lists shorter than the viewport always park at the top.
        assert_eq!(follow(25, 25, 10, 5), 0);
    }
}
