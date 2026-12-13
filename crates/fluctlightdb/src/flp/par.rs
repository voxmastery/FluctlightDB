//! A small scoped work queue for the pack writer (std threads only).
//!
//! Checkpoint encoding has two kinds of independent work: per-engram checks and per-section
//! deflate. Both are pure functions of borrowed data, so [`map_indexed`] runs them on a few
//! scoped threads and returns the results in index order. The output never depends on the
//! thread count.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Default cap on pack threads: the checks and deflate scale to about this many cores on
/// the M1 stores, and a checkpoint should not take over a shared machine.
const PACK_THREADS_DEFAULT: usize = 4;

/// Pack worker cap: `FLUCTLIGHT_PACK_THREADS` (`1` = everything on the calling thread), else
/// the available parallelism up to [`PACK_THREADS_DEFAULT`].
pub(crate) fn thread_cap() -> usize {
    std::env::var("FLUCTLIGHT_PACK_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&t| t >= 1)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |p| p.get())
                .min(PACK_THREADS_DEFAULT)
        })
}

/// `f(i)` for every `i` in `0..n`, on up to `threads` threads (the calling thread is one of
/// them). Results come back in index order.
///
/// Workers claim the next unclaimed index, so items of uneven cost balance by themselves.
/// A worker that cannot be spawned leaves its share to the others. A panic in `f` is
/// re-raised on the calling thread.
pub(crate) fn map_indexed<R, F>(n: usize, threads: usize, f: F) -> Vec<R>
where
    R: Send,
    F: Fn(usize) -> R + Sync,
{
    let threads = threads.min(n).max(1);
    if threads == 1 {
        return (0..n).map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || {
        let mut out = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                return out;
            }
            out.push((i, f(i)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("flp-pack".into())
                    .spawn_scoped(scope, work)
                    .ok()
            })
            .collect();
        let mut all = work();
        all.reserve(n.saturating_sub(all.len()));
        for worker in workers {
            match worker.join() {
                Ok(part) => all.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        all
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    debug_assert_eq!(done.len(), n);
    done.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_results_are_in_index_order_for_any_thread_count() {
        let want: Vec<u64> = (0..37u64).map(|i| i * i + 1).collect();
        for threads in [0, 1, 2, 3, 8, 64] {
            let got = map_indexed(37, threads, |i| (i as u64) * (i as u64) + 1);
            assert_eq!(got, want, "threads {threads}");
        }
        assert!(map_indexed(0, 4, |i| i).is_empty());
    }

    #[test]
    fn a_panicking_item_panics_the_caller() {
        let outcome = std::panic::catch_unwind(|| {
            map_indexed(16, 4, |i| {
                assert_ne!(i, 11, "item 11 fails");
                i
            })
        });
        assert!(outcome.is_err());
    }
}
