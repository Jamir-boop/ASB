//! Which entries of a chat or of a message thread have a block.

use std::cell::Cell;
use std::ops::Range;

/// The entries that have a block. The other blocks come while the program is idle.
pub type BuiltBlocks = Cell<(usize, usize)>;

/// Adds blocks above or below the built ones until they fill the height, and one block more. `add` builds the block of an entry and gives its
/// height.
pub fn fill_thread(built: &BuiltBlocks, count: usize, is_up: bool, mut need: f64, mut add: impl FnMut(usize) -> f64) {
    let mut is_filled = false;
    while !is_filled {
        let (start, end) = built.get();
        let index = if is_up { start.checked_sub(1) } else { Some(end) };
        let Some(index) = index.filter(|index| *index < count) else { return };
        built.set(if is_up { (index, end) } else { (start, index + 1) });
        // The block that is built when the height is already filled is the one block more.
        is_filled = need <= 0.0;
        need -= add(index);
    }
}

/// The blocks that stay when the entries change: the first equal ones, when the built blocks start at the first entry.
pub fn kept_blocks(built: Range<usize>, count: usize, is_equal: impl FnMut(&usize) -> bool) -> usize {
    if built.start > 0 { 0 } else { (0..built.end.min(count)).take_while(is_equal).count() }
}
