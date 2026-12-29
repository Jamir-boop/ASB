//! `Array.prototype.sort` of V8 (`third_party/v8/builtins/array-sort.tq`), for a comparison that is no total order: the sort of std can
//! panic then, and each other sort gives another order. The steps and their order are the ones of V8.

use std::ops::Range;

/// The wins of one run after which a merge looks for a whole block (`kMinGallopWins`).
const MIN_GALLOP: usize = 7;

/// "The first item goes before the second one": the comparison gives a number below 0. The items are named by their index in the list.
type IsBefore<'a> = &'a dyn Fn(usize, usize) -> bool;

/// The indexes of the items of a list with `length` items, in sorted order.
pub fn sorted_order(length: usize, is_before: IsBefore) -> Vec<usize> {
    let mut sort = Sort { order: (0..length).collect(), runs: Vec::new(), min_gallop: MIN_GALLOP, is_before };
    let min_run = min_run_length(length);
    let mut start = 0;
    while start < length {
        let rest = &mut sort.order[start..];
        let mut size = first_run(rest, is_before);
        if size < min_run {
            let forced = min_run.min(rest.len());
            insert_after_run(&mut rest[..forced], size, is_before);
            size = forced;
        }
        sort.runs.push(start..start + size);
        sort.merge_unbalanced_runs();
        start += size;
    }
    sort.merge_all_runs();
    sort.order
}

/// The length for a list below 64, else 32 to 64, so that the number of runs is a power of 2 or a little less.
fn min_run_length(mut length: usize) -> usize {
    let mut has_rest = 0;
    while length >= 64 {
        has_rest |= length & 1;
        length >>= 1;
    }
    length + has_rest
}

/// The length of the first run that is in order. A run in the opposite order is turned around.
fn first_run(items: &mut [usize], is_before: IsBefore) -> usize {
    let is_before = |pair: &[usize]| is_before(pair[1], pair[0]);
    let descending = items.windows(2).next().is_some_and(is_before);
    let length = items.len().min(1 + items.windows(2).take_while(|pair| is_before(pair) == descending).count());
    if descending {
        items[..length].reverse();
    }
    length
}

/// A binary insertion of each item after the first `sorted` ones.
fn insert_after_run(items: &mut [usize], sorted: usize, is_before: IsBefore) {
    for next in sorted..items.len() {
        let (mut low, mut high) = (0, next);
        while low < high {
            let middle = usize::midpoint(low, high);
            if is_before(items[next], items[middle]) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        items[low..=next].rotate_right(1);
    }
}

/// The place in `items` before which `is_left` holds. The search starts at `hint`, with steps that double.
fn gallop(items: &[usize], hint: usize, is_left: impl Fn(usize) -> bool) -> usize {
    let (mut last, mut offset) = (0, 1);
    let (mut low, mut high);
    if is_left(items[hint]) {
        let limit = items.len() - hint;
        while offset < limit && is_left(items[hint + offset]) {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (low, high) = (hint + last + 1, hint + offset.min(limit));
    } else {
        let limit = hint + 1;
        while offset < limit && !is_left(items[hint - offset]) {
            (last, offset) = (offset, 2 * offset + 1);
        }
        (low, high) = (limit - offset.min(limit), hint - last);
    }
    while low < high {
        let middle = usize::midpoint(low, high);
        if is_left(items[middle]) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

struct Sort<'a> {
    order: Vec<usize>,
    /// The sorted parts of `order` that wait for a merge.
    runs: Vec<Range<usize>>,
    min_gallop: usize,
    is_before: IsBefore<'a>,
}

impl Sort<'_> {
    /// Merges until each run is longer than the next one, and longer than the next two together.
    fn merge_unbalanced_runs(&mut self) {
        while self.runs.len() > 1 {
            let size = |index: usize| self.runs[index].len();
            let is_balanced = |index: usize| index < 2 || size(index - 2) > size(index - 1) + size(index);
            let last = self.runs.len() - 1;
            if !is_balanced(last) || !is_balanced(last - 1) {
                self.merge_at(if size(last - 2) < size(last) { last - 2 } else { last - 1 });
            } else if size(last - 1) <= size(last) {
                self.merge_at(last - 1);
            } else {
                return;
            }
        }
    }

    fn merge_all_runs(&mut self) {
        while self.runs.len() > 1 {
            let size = |index: usize| self.runs[index].len();
            let last = self.runs.len() - 1;
            self.merge_at(if last > 1 && size(last - 2) < size(last) { last - 2 } else { last - 1 });
        }
    }

    /// Merges a run and the next one.
    fn merge_at(&mut self, index: usize) {
        let is_before = self.is_before;
        let right = self.runs.remove(index + 1);
        let left = self.runs[index].clone();
        self.runs[index].end = right.end;
        // The items of the left run before the first right one, and of the right run after the last left one, are in place.
        let first_right = self.order[right.start];
        let start = left.start + gallop(&self.order[left.clone()], 0, |item| !is_before(first_right, item));
        if start == left.end {
            return;
        }
        let last_left = self.order[left.end - 1];
        let size = gallop(&self.order[right.clone()], right.len() - 1, |item| is_before(item, last_left));
        if size > 0 {
            let run = &mut self.order[start..right.start + size];
            Merge::new(run, left.end - start).run(&mut self.min_gallop, is_before);
        }
    }
}

/// The merge of the two sorted parts of `run`. The shorter part goes to `copy`. A copy of the left part fills `run` from the start
/// (`MergeLow`), and a copy of the right part fills it from the end (`MergeHigh`).
struct Merge<'a> {
    run: &'a mut [usize],
    copy: Vec<usize>,
    /// The items that wait: one range is in `copy`, the other one in `run`.
    left: Range<usize>,
    right: Range<usize>,
    from_start: bool,
}

impl<'a> Merge<'a> {
    fn new(run: &'a mut [usize], middle: usize) -> Self {
        let size = run.len();
        if middle <= size - middle {
            Self { copy: run[..middle].to_vec(), run, left: 0..middle, right: middle..size, from_start: true }
        } else {
            Self { copy: run[middle..].to_vec(), run, left: 0..middle, right: 0..size - middle, from_start: false }
        }
    }

    fn left_items(&self) -> &[usize] {
        if self.from_start { &self.copy[self.left.clone()] } else { &self.run[self.left.clone()] }
    }

    fn right_items(&self) -> &[usize] {
        if self.from_start { &self.run[self.right.clone()] } else { &self.copy[self.right.clone()] }
    }

    fn next(&self, items: &[usize]) -> usize {
        items[if self.from_start { 0 } else { items.len() - 1 }]
    }

    /// Moves the next `count` items of the left part to their place.
    fn take_left(&mut self, count: usize) {
        if self.from_start {
            let to = self.right.start - self.left.len();
            self.run[to..to + count].copy_from_slice(&self.copy[self.left.start..self.left.start + count]);
            self.left.start += count;
        } else {
            let from = self.left.end - count;
            self.run.copy_within(from..self.left.end, from + self.right.len());
            self.left.end = from;
        }
    }

    fn take_right(&mut self, count: usize) {
        if self.from_start {
            let from = self.right.start;
            self.run.copy_within(from..from + count, from - self.left.len());
            self.right.start += count;
        } else {
            let from = self.right.end - count;
            let to = self.left.end + from;
            self.run[to..to + count].copy_from_slice(&self.copy[from..self.right.end]);
            self.right.end = from;
        }
    }

    /// No comparison is left: the last item of the copy goes to the far end.
    fn is_done(&self) -> bool {
        let (copied, other) = if self.from_start { (&self.left, &self.right) } else { (&self.right, &self.left) };
        copied.len() <= 1 || other.is_empty()
    }

    fn run(mut self, min_gallop: &mut usize, is_before: IsBefore) {
        if self.from_start {
            self.take_right(1);
        } else {
            self.take_left(1);
        }
        if !self.is_done() {
            self.merge(min_gallop, is_before);
        }
        // The rest that is in `run` moves first, so that the rest of the copy does not write over it.
        if self.from_start {
            self.take_right(self.right.len());
            self.take_left(self.left.len());
        } else {
            self.take_left(self.left.len());
            self.take_right(self.right.len());
        }
    }

    fn merge(&mut self, min_gallop: &mut usize, is_before: IsBefore) {
        loop {
            let (mut left_wins, mut right_wins) = (0, 0);
            while left_wins.max(right_wins) < *min_gallop {
                let right_is_first = is_before(self.next(self.right_items()), self.next(self.left_items()));
                if right_is_first == self.from_start {
                    self.take_right(1);
                    (left_wins, right_wins) = (0, right_wins + 1);
                } else {
                    self.take_left(1);
                    (left_wins, right_wins) = (left_wins + 1, 0);
                }
                if self.is_done() {
                    return;
                }
            }
            // One part wins often: move whole blocks, for as long as they are long.
            *min_gallop += 1;
            loop {
                *min_gallop = (*min_gallop - 1).max(1);
                let next_right = self.next(self.right_items());
                left_wins = self.block(self.left_items(), |item| !is_before(next_right, item));
                self.take_left(left_wins);
                if self.is_done() {
                    return;
                }
                self.take_right(1);
                if self.is_done() {
                    return;
                }
                let next_left = self.next(self.left_items());
                right_wins = self.block(self.right_items(), |item| is_before(item, next_left));
                self.take_right(right_wins);
                if self.is_done() {
                    return;
                }
                self.take_left(1);
                if self.is_done() {
                    return;
                }
                if left_wins.max(right_wins) < MIN_GALLOP {
                    break;
                }
            }
            *min_gallop += 1;
        }
    }

    /// How many of the next items go before the next item of the other part.
    fn block(&self, items: &[usize], is_left: impl Fn(usize) -> bool) -> usize {
        if self.from_start { gallop(items, 0, is_left) } else { items.len() - gallop(items, items.len() - 1, is_left) }
    }
}
