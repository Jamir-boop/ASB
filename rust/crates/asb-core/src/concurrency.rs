use std::sync::Mutex;
use std::thread::Builder;

use crate::program::for_thread;

/// The results of `mapper(item, index)` in the order of the items, with at most `concurrency` calls at a time. The calls run on this thread and on
/// others that end before this function returns. When the system gives no thread, this one does all the work.
pub fn map_with_concurrency<T: Sync, R: Send>(
    items: &[T],
    concurrency: usize,
    mapper: impl Fn(&T, usize) -> R + Sync,
) -> Vec<R> {
    let threads = items.len().min(concurrency.max(1));
    if threads <= 1 {
        return items.iter().enumerate().map(|(index, item)| mapper(item, index)).collect();
    }
    let queue = Mutex::new(items.iter().enumerate());
    let work = || {
        let mut results = Vec::new();
        loop {
            // The lock ends here, before the call of the mapper.
            let next = queue.lock().expect("no code panics with this lock").next();
            let Some((index, item)) = next else { return results };
            results.push((index, mapper(item, index)));
        }
    };
    let mut results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> =
            (1..threads).map_while(|_| Builder::new().spawn_scoped(scope, for_thread(work)).ok()).collect();
        let own = work();
        let others = handles.into_iter().map(|handle| handle.join());
        own.into_iter()
            .chain(others.flat_map(|results| results.unwrap_or_else(|panic| std::panic::resume_unwind(panic))))
            .collect()
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}
