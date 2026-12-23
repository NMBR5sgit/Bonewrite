//! Deterministic fork-join helpers (ADR-0040).
//!
//! The rule that keeps parallel results bit-identical to sequential ones:
//! work is split into contiguous index ranges (or independent tasks), every
//! item is computed by exactly the same code as in the sequential build, and
//! results are joined **in index order**. Nothing is ever reduced across
//! threads, so floating-point summation order never depends on scheduling or
//! on the thread count. `threads == 1` runs everything inline on the caller.
//!
//! Thread count: an explicit request (`AutoSettings::threads`), else the
//! `BONEWRITE_THREADS` environment variable, else every available core.

use std::ops::Range;
use std::sync::OnceLock;

/// Environment variable that caps the worker threads (`1` = sequential).
pub const ENV_THREADS: &str = "BONEWRITE_THREADS";

/// Worker threads when nothing is requested explicitly: `BONEWRITE_THREADS`
/// (a positive integer) or the number of available cores. Read once.
pub fn default_threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var(ENV_THREADS)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
    })
}

/// `requested` threads, or [`default_threads`] when it is 0.
pub fn resolve(requested: usize) -> usize {
    if requested == 0 { default_threads() } else { requested }
}

/// `0..n` as at most `parts` contiguous, near-equal ranges (earlier ranges
/// take the remainder). Never returns an empty range; `n == 0` gives none.
pub fn partition(n: usize, parts: usize) -> Vec<Range<usize>> {
    let parts = parts.clamp(1, n.max(1));
    let (base, extra) = (n / parts, n % parts);
    let mut out = Vec::with_capacity(parts);
    let mut start = 0;
    for p in 0..parts {
        let len = base + usize::from(p < extra);
        if len > 0 {
            out.push(start..start + len);
        }
        start += len;
    }
    out
}

/// Run `f` once per part of a fixed partition of `0..n` and return the
/// results in range order. Parts hold at least `min_per_part` items, so small
/// inputs stay on the calling thread.
pub fn map_parts<T: Send>(n: usize, threads: usize, min_per_part: usize, f: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    let parts = threads.max(1).min(n / min_per_part.max(1)).max(1);
    let ranges = partition(n, parts);
    if ranges.len() <= 1 {
        return ranges.into_iter().map(f).collect();
    }
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = ranges.into_iter().map(|r| s.spawn(move || f(r))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    })
}

/// [`map_parts`] for per-item results: the concatenation equals
/// `(0..n).flat_map(...)` run sequentially.
pub fn map_ranges<T: Send>(n: usize, threads: usize, min_per_part: usize, f: impl Fn(Range<usize>) -> Vec<T> + Sync) -> Vec<T> {
    let mut parts = map_parts(n, threads, min_per_part, f);
    if parts.len() == 1 {
        return parts.pop().unwrap_or_default();
    }
    let mut out = Vec::with_capacity(parts.iter().map(Vec::len).sum());
    for p in parts {
        out.extend(p);
    }
    out
}

/// Run one independent task per index of `tasks` (one thread each, so keep
/// the range at most the number of threads you want in flight) and return the
/// results in index order.
pub fn map_tasks<T: Send>(tasks: Range<usize>, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if tasks.len() <= 1 {
        return tasks.map(f).collect();
    }
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = tasks.map(|i| s.spawn(move || f(i))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    })
}
