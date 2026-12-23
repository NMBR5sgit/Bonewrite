//! Deterministic chunked parallelism for skinning (ADR-0040).
//!
//! Every output element is written by exactly one thread, computed by the
//! same code as in the sequential build, from read-only inputs. The split is
//! a fixed contiguous partition, nothing is reduced across threads, so the
//! result is bit-identical for every thread count. `threads == 1` runs inline.
//!
//! The default thread count is `BONEWRITE_THREADS` (a positive integer) or
//! every available core, read once.

use std::sync::OnceLock;

/// Vertices per worker below which spawning threads costs more than it saves.
pub const MIN_PER_THREAD: usize = 16 * 1024;

/// Environment variable that caps the worker threads (`1` = sequential).
pub const ENV_THREADS: &str = "BONEWRITE_THREADS";

/// Worker threads when nothing is requested: [`ENV_THREADS`] or all cores.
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

/// Contiguous part sizes of `n` items over at most `parts` parts, earlier
/// parts taking the remainder; never an empty part.
fn part_sizes(n: usize, parts: usize) -> Vec<usize> {
    let parts = parts.clamp(1, n.max(1));
    let (base, extra) = (n / parts, n % parts);
    (0..parts).map(|p| base + usize::from(p < extra)).filter(|&len| len > 0).collect()
}

/// Run `f(start, a_chunk, b_chunk)` over a fixed partition of `a`. `b` is
/// split by the same sizes when it is as long as `a`, otherwise every chunk
/// gets an empty `b` (used when there are no normals). Parts hold at least
/// [`MIN_PER_THREAD`] items.
pub fn for_chunks<A: Send, B: Send>(a: &mut [A], b: &mut [B], threads: usize, f: impl Fn(usize, &mut [A], &mut [B]) + Sync) {
    let sizes = part_sizes(a.len(), threads.max(1).min(a.len() / MIN_PER_THREAD));
    let paired = b.len() == a.len();
    if sizes.len() <= 1 {
        f(0, a, if paired { b } else { &mut [] });
        return;
    }
    let f = &f;
    std::thread::scope(|s| {
        let (mut rest_a, mut rest_b) = (a, b);
        let mut start = 0;
        let mut handles = Vec::with_capacity(sizes.len());
        for len in sizes {
            let (ca, ra) = std::mem::take(&mut rest_a).split_at_mut(len);
            rest_a = ra;
            let cb: &mut [B] = if paired {
                let (cb, rb) = std::mem::take(&mut rest_b).split_at_mut(len);
                rest_b = rb;
                cb
            } else {
                &mut []
            };
            let from = start;
            handles.push(s.spawn(move || f(from, ca, cb)));
            start += len;
        }
        for h in handles {
            if let Err(e) = h.join() {
                std::panic::resume_unwind(e);
            }
        }
    });
}
