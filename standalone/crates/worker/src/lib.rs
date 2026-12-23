//! Crash isolation for native plugins (spec §9.9, ADR-0005, ADR-0029).
//!
//! Native importers and exporters run in a separate `bonewrite-worker`
//! process, so a bad file or a buggy plugin cannot take the editor down:
//!
//! * [`WorkerLoader`] is a `bw_plugin_host::PackageLoader`. Added with
//!   `Registry::add_loader`, it takes over every native package and returns
//!   a [`WorkerAdapter`] (`backend() == "worker"`). Selection, option
//!   validation, capability roots, provenance and validation stay in the
//!   editor's registry, as for any backend (ADR-0025).
//! * The worker binary ([`serve`]) loads the one package with its own
//!   in-process `Registry` and serves framed requests ([`protocol`]) on
//!   stdin/stdout.
//! * A crash, a timeout or a protocol violation fails only the operation in
//!   flight, with a report saying what happened (`WORKER_CRASHED`,
//!   `WORKER_TIMEOUT`, `WORKER_PROTOCOL`: exit status, last stderr lines,
//!   last progress, logs received). The next operation starts a new worker.
//!
//! Use [`WorkerLoader::discover`] to find the installed worker; when it
//! returns `None`, native plugins stay in-process and the application should
//! say so in the plugin notes.

mod client;
pub mod protocol;
pub mod serve;

pub use client::{WORKER_EXE, WorkerAdapter, WorkerLoader, WorkerPolicy, merge_reports};
