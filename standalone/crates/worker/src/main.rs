//! `bonewrite-worker`: runs one native plugin package for the editor
//! (ADR-0029). Not meant to be started by hand; see `bw_worker::serve`.

use bw_core::naming::WORKER_BINARY;

fn main() {
    // Panic hook (ADR-0034): a panic in the isolated worker writes a local,
    // anonymous crash report next to the editor's.
    if let Some(dir) = bw_platform::crash_dir() {
        bw_crash::install(WORKER_BINARY, env!("CARGO_PKG_VERSION"), &dir);
    }
    std::process::exit(bw_worker::serve::run(std::env::args_os().skip(1)));
}