//! Engine, sandbox state, host imports and the per-operation session.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bonewrite_wasm_guest::envelope::{Packed, pack, unpack};
use bw_plugin_abi::*;
use bw_plugin_host::{Granted, ProgressCallback};
use wasmtime::{
    Caller, Config, Engine, Error, Extern, ExternType, FuncType, Instance, Linker, Memory, Module, ResourceLimiter, Store, Trap, TypedFunc, UpdateDeadline, ValType, WasmParams,
    WasmResults,
};

use crate::WasmLimits;

/// Import module of every host function.
pub(crate) const HOST_MODULE: &str = "bw_host";

/// Host functions and their signatures (`params>results`, i = i32,
/// I = i64, f = f32).
pub(crate) const HOST_IMPORTS: &[(&str, &str)] =
    &[("log", "iii>"), ("progress", "fii>"), ("is_cancelled", ">i"), ("file_name", ">I"), ("read_file", "ii>I"), ("write_file", "iiii>i")];

/// Exports every module needs, and per kind.
pub(crate) const BASE_EXPORTS: &[(&str, &str)] = &[("bw_alloc", "i>i"), ("bw_free", "ii>"), ("bw_info", ">I")];
pub(crate) const IMPORTER_EXPORTS: &[(&str, &str)] = &[("bw_can_read", "iiii>i"), ("bw_probe", "iiii>i"), ("bw_import", "iiii>I")];
pub(crate) const EXPORTER_EXPORTS: &[(&str, &str)] = &[("bw_validate", "ii>I"), ("bw_export", "iiii>I")];
pub(crate) const SCRIPT_EXPORTS: &[(&str, &str)] = &[("bw_run_script", "iiii>I")];

/// Largest sidecar file a module may read (also bounded by its memory cap).
pub(crate) const MAX_READ_BYTES: u64 = 2 << 30;
/// Total log text kept per operation; later messages are counted, not kept.
pub(crate) const MAX_LOG_BYTES: usize = 16 << 20;
/// Epoch tick: the granularity of cancellation and timeouts.
const TICK: Duration = Duration::from_millis(1);

// ---------------------------------------------------------------- engine

/// One engine per loader. Fuel (deterministic instruction budget) and epoch
/// interruption (cancellation, timeouts) are always on; NaNs are
/// canonicalized and relaxed SIMD is off so results do not depend on the
/// CPU; threads, memory64 and multi-memory are off.
pub(crate) fn new_engine() -> Result<Engine, String> {
    let mut c = Config::new();
    c.consume_fuel(true)
        .epoch_interruption(true)
        .cranelift_nan_canonicalization(true)
        .wasm_relaxed_simd(false)
        // Threads: the `threads` cargo feature is not compiled in.
        .wasm_memory64(false)
        .wasm_multi_memory(false);
    Engine::new(&c).map_err(|e| format!("cannot create the WASM engine: {e}"))
}

fn val_char(v: &ValType) -> char {
    match v {
        ValType::I32 => 'i',
        ValType::I64 => 'I',
        ValType::F32 => 'f',
        ValType::F64 => 'F',
        _ => '?',
    }
}

pub(crate) fn func_sig(ft: &FuncType) -> String {
    let p: String = ft.params().map(|v| val_char(&v)).collect();
    let r: String = ft.results().map(|v| val_char(&v)).collect();
    format!("{p}>{r}")
}

fn describe(ty: &ExternType) -> String {
    match ty {
        ExternType::Func(ft) => {
            let p: Vec<String> = ft.params().map(|v| v.to_string()).collect();
            let r: Vec<String> = ft.results().map(|v| v.to_string()).collect();
            format!("func({}) -> ({})", p.join(", "), r.join(", "))
        }
        ExternType::Memory(_) => "memory".into(),
        ExternType::Table(_) => "table".into(),
        ExternType::Global(_) => "global".into(),
        _ => "non-function item".into(),
    }
}

/// Refuse every import the host does not provide (no WASI, no `env`).
pub(crate) fn check_imports(module: &Module) -> Result<(), String> {
    let mut unknown = Vec::new();
    for imp in module.imports() {
        let ok = imp.module() == HOST_MODULE
            && match imp.ty() {
                ExternType::Func(ft) => HOST_IMPORTS.iter().any(|(n, s)| *n == imp.name() && func_sig(&ft) == *s),
                _ => false,
            };
        if !ok {
            unknown.push(format!("{}.{} ({})", imp.module(), imp.name(), describe(&imp.ty())));
        }
    }
    if unknown.is_empty() {
        return Ok(());
    }
    let known: Vec<&str> = HOST_IMPORTS.iter().map(|(n, _)| *n).collect();
    Err(format!(
        "module imports {} item(s) the Bonewrite WASM host does not provide: {}. Only {HOST_MODULE}.{{{}}} exist (no WASI, no other modules)",
        unknown.len(),
        unknown.join(", "),
        known.join(", ")
    ))
}

/// Check that the module exports `memory` and the listed functions.
pub(crate) fn check_exports(module: &Module, wanted: &[(&str, &str)]) -> Result<(), String> {
    match module.get_export("memory") {
        Some(ExternType::Memory(m)) if !m.is_64() && !m.is_shared() => {}
        Some(_) => return Err("export 'memory' must be a 32-bit, non-shared linear memory".into()),
        None => return Err("module does not export 'memory'".into()),
    }
    let mut problems = Vec::new();
    for (name, sig) in wanted {
        match module.get_export(name) {
            Some(ExternType::Func(ft)) if func_sig(&ft) == *sig => {}
            Some(ty) => problems.push(format!("{name} has type {}, expected {sig}", describe(&ty))),
            None => problems.push(format!("{name} is missing")),
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(format!("required exports: {}", problems.join("; "))) }
}

// ---------------------------------------------------------------- state

/// Why the host stopped a module (carried through wasmtime as an error).
#[derive(Debug)]
pub(crate) enum Stop {
    Cancelled,
    Timeout(Duration),
    MemoryLimit { desired: usize, limit: usize },
    TableLimit { desired: usize, limit: usize },
    Abi(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Cancelled => write!(f, "cancelled"),
            Stop::Timeout(t) => write!(f, "time limit of {} ms exceeded", t.as_millis()),
            Stop::MemoryLimit { desired, limit } => write!(f, "linear memory of {desired} bytes requested, limit is {limit} bytes"),
            Stop::TableLimit { desired, limit } => write!(f, "table of {desired} elements requested, limit is {limit}"),
            Stop::Abi(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for Stop {}

fn abi(msg: impl Into<String>) -> Error {
    Error::new(Stop::Abi(msg.into()))
}

pub(crate) struct Limiter {
    memory_bytes: usize,
    table_elements: usize,
}

impl ResourceLimiter for Limiter {
    fn memory_growing(&mut self, _current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.memory_bytes {
            return Err(Error::new(Stop::MemoryLimit { desired, limit: self.memory_bytes }));
        }
        Ok(true)
    }
    fn table_growing(&mut self, _current: usize, desired: usize, _maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.table_elements {
            return Err(Error::new(Stop::TableLimit { desired, limit: self.table_elements }));
        }
        Ok(true)
    }
    fn instances(&self) -> usize {
        1
    }
    fn memories(&self) -> usize {
        1
    }
    fn tables(&self) -> usize {
        4
    }
}

/// File capabilities of one operation (same rules as the native gate,
/// ADR-0011): a grant **and** a canonical path inside a root.
#[derive(Default)]
pub(crate) struct Io {
    pub granted: Granted,
    pub read_roots: Vec<PathBuf>,
    pub write_roots: Vec<PathBuf>,
    /// Relative module paths resolve here (import file / export target dir).
    pub base_dir: Option<PathBuf>,
}

impl Io {
    fn resolve(&self, p: &str) -> Option<PathBuf> {
        let path = Path::new(p);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        self.base_dir.as_ref().map(|b| b.join(path))
    }
}

fn within(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| path.starts_with(r))
}

/// Store data of one operation.
pub(crate) struct HostState {
    limiter: Limiter,
    io: Io,
    file_name: String,
    cancel: Arc<AtomicBool>,
    progress: Option<ProgressCallback>,
    deadline: Option<(Instant, Duration)>,
    max_read: u64,
    log_bytes: usize,
    logs_dropped: usize,
    pub logs: Vec<(i32, String)>,
    pub denied: Vec<String>,
}

/// What an operation leaves behind besides its result.
pub(crate) struct Trace {
    pub logs: Vec<(i32, String)>,
    pub denied: Vec<String>,
}

impl HostState {
    pub fn new(limits: &WasmLimits, io: Io, file_name: String, cancel: Arc<AtomicBool>, progress: Option<ProgressCallback>) -> Self {
        Self {
            limiter: Limiter { memory_bytes: limits.memory_bytes, table_elements: limits.table_elements },
            io,
            file_name,
            cancel,
            progress,
            deadline: limits.timeout.map(|t| (Instant::now() + t, t)),
            max_read: MAX_READ_BYTES.min(limits.memory_bytes as u64),
            log_bytes: 0,
            logs_dropped: 0,
            logs: Vec::new(),
            denied: Vec::new(),
        }
    }

    /// No capabilities, no file, never cancelled (load checks, sniffing).
    pub fn inert(limits: &WasmLimits) -> Self {
        Self::new(limits, Io::default(), String::new(), Arc::default(), None)
    }

    fn trace(mut self) -> Trace {
        if self.logs_dropped > 0 {
            self.logs.push((RIG_LOG_WARN, format!("{} further log message(s) dropped: log limit of {MAX_LOG_BYTES} bytes reached", self.logs_dropped)));
        }
        Trace { logs: self.logs, denied: self.denied }
    }

    fn deny(&mut self, what: String) -> i32 {
        self.denied.push(what);
        RIG_ERR_PERMISSION
    }

    fn log(&mut self, level: i32, msg: String) {
        if self.log_bytes + msg.len() > MAX_LOG_BYTES {
            self.logs_dropped += 1;
            return;
        }
        self.log_bytes += msg.len();
        self.logs.push((level.clamp(RIG_LOG_DEBUG, RIG_LOG_ERROR), msg));
    }

    /// Mirrors `host_read_file` of the native host.
    fn read(&mut self, p: &str) -> Result<Vec<u8>, i32> {
        if !self.io.granted.read_files {
            return Err(self.deny(format!("read_files not granted (read {p})")));
        }
        let Some(full) = self.io.resolve(p) else { return Err(RIG_ERR_NOT_FOUND) };
        let Ok(canon) = std::fs::canonicalize(&full) else { return Err(RIG_ERR_NOT_FOUND) };
        if !within(&canon, &self.io.read_roots) {
            return Err(self.deny(format!("read outside allowed directories: {p}")));
        }
        let Ok(meta) = std::fs::metadata(&canon) else { return Err(RIG_ERR_IO) };
        if !meta.is_file() {
            return Err(RIG_ERR_NOT_FOUND);
        }
        if meta.len() > self.max_read {
            return Err(RIG_ERR_IO);
        }
        std::fs::read(&canon).map_err(|_| RIG_ERR_IO)
    }

    /// Mirrors `host_write_file` of the native host.
    fn write(&mut self, p: &str, data: &[u8]) -> i32 {
        if !self.io.granted.write_files {
            return self.deny(format!("write_files not granted (write {p})"));
        }
        let Some(target) = self.io.resolve(p) else { return RIG_ERR_NOT_FOUND };
        let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { return RIG_ERR_INVALID };
        let Ok(canon_parent) = std::fs::canonicalize(parent) else { return RIG_ERR_NOT_FOUND };
        let canon = canon_parent.join(name);
        if !within(&canon, &self.io.write_roots) {
            return self.deny(format!("write outside allowed directories: {p}"));
        }
        if canon.is_dir() {
            return RIG_ERR_INVALID;
        }
        match std::fs::write(&canon, data) {
            Ok(()) => RIG_OK,
            Err(_) => RIG_ERR_IO,
        }
    }
}

// ---------------------------------------------------------------- host functions

fn memory_of(caller: &mut Caller<'_, HostState>) -> wasmtime::Result<Memory> {
    caller.get_export("memory").and_then(Extern::into_memory).ok_or_else(|| abi("module has no 'memory' export"))
}

/// Copy `len` bytes at `ptr` out of guest memory (bounds-checked).
fn read_guest(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32, what: &str) -> wasmtime::Result<Vec<u8>> {
    let mem = memory_of(caller)?;
    let data = mem.data(&*caller);
    let (p, n) = (ptr as u32 as usize, len as u32 as usize);
    match p.checked_add(n).filter(|end| *end <= data.len()) {
        Some(end) => Ok(data[p..end].to_vec()),
        None => Err(abi(format!("{what}: buffer {p:#x}+{n} is outside linear memory ({} bytes)", data.len()))),
    }
}

/// Allocate a guest buffer with `bw_alloc` and copy `bytes` into it.
fn write_guest(caller: &mut Caller<'_, HostState>, bytes: &[u8], what: &str) -> wasmtime::Result<i64> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let len = i32::try_from(bytes.len()).map_err(|_| abi(format!("{what}: {} bytes do not fit the 32-bit ABI", bytes.len())))?;
    let alloc = caller
        .get_export("bw_alloc")
        .and_then(Extern::into_func)
        .ok_or_else(|| abi("module has no 'bw_alloc' export"))?
        .typed::<i32, i32>(&*caller)?;
    let ptr = alloc.call(&mut *caller, len)?;
    if ptr == 0 {
        return Err(abi(format!("{what}: bw_alloc({len}) returned 0")));
    }
    let mem = memory_of(caller)?;
    mem.write(&mut *caller, ptr as u32 as usize, bytes).map_err(|_| abi(format!("{what}: bw_alloc returned {ptr:#x}, outside linear memory")))?;
    Ok(pack(ptr as u32, len as u32))
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

pub(crate) fn new_linker(engine: &Engine) -> Result<Linker<HostState>, String> {
    let mut l: Linker<HostState> = Linker::new(engine);
    let err = |e: Error| format!("cannot define host functions: {e}");
    l.func_wrap(HOST_MODULE, "log", |mut c: Caller<'_, HostState>, level: i32, ptr: i32, len: i32| -> wasmtime::Result<()> {
        let msg = utf8(read_guest(&mut c, ptr, len, "log")?);
        c.data_mut().log(level, msg);
        Ok(())
    })
    .map_err(err)?;
    l.func_wrap(HOST_MODULE, "progress", |mut c: Caller<'_, HostState>, fraction: f32, ptr: i32, len: i32| -> wasmtime::Result<()> {
        let msg = utf8(read_guest(&mut c, ptr, len, "progress")?);
        let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        if let Some(cb) = c.data_mut().progress.as_mut() {
            cb(f, &msg);
        }
        Ok(())
    })
    .map_err(err)?;
    l.func_wrap(HOST_MODULE, "is_cancelled", |c: Caller<'_, HostState>| -> i32 { c.data().cancel.load(Ordering::Relaxed) as i32 }).map_err(err)?;
    l.func_wrap(HOST_MODULE, "file_name", |mut c: Caller<'_, HostState>| -> wasmtime::Result<i64> {
        let name = c.data().file_name.clone();
        write_guest(&mut c, name.as_bytes(), "file_name")
    })
    .map_err(err)?;
    l.func_wrap(HOST_MODULE, "read_file", |mut c: Caller<'_, HostState>, ptr: i32, len: i32| -> wasmtime::Result<i64> {
        let Ok(path) = String::from_utf8(read_guest(&mut c, ptr, len, "read_file path")?) else { return Ok(RIG_ERR_INVALID as i64) };
        match c.data_mut().read(&path) {
            Ok(bytes) => write_guest(&mut c, &bytes, "read_file"),
            Err(code) => Ok(code as i64),
        }
    })
    .map_err(err)?;
    l.func_wrap(HOST_MODULE, "write_file", |mut c: Caller<'_, HostState>, ptr: i32, len: i32, data: i32, data_len: i32| -> wasmtime::Result<i32> {
        let Ok(path) = String::from_utf8(read_guest(&mut c, ptr, len, "write_file path")?) else { return Ok(RIG_ERR_INVALID) };
        let bytes = read_guest(&mut c, data, data_len, "write_file data")?;
        Ok(c.data_mut().write(&path, &bytes))
    })
    .map_err(err)?;
    Ok(l)
}

// ---------------------------------------------------------------- session

/// A failed operation step, before it becomes a [`bw_plugin_host::Failure`].
#[derive(Debug)]
pub(crate) enum OpError {
    Cancelled,
    /// The sandbox stopped the module or the module broke the ABI: a
    /// report code (`WASM_*`) and message; maps to `RIG_ERR_INTERNAL`.
    Stopped { code: &'static str, message: String },
    /// The module returned a bare negative code instead of an envelope.
    Code(i32),
}

impl OpError {
    pub fn abi(message: impl Into<String>) -> Self {
        OpError::Stopped { code: "WASM_ABI_VIOLATION", message: message.into() }
    }
    pub fn envelope(message: impl Into<String>) -> Self {
        OpError::Stopped { code: "WASM_ENVELOPE_INVALID", message: message.into() }
    }
}

/// The compiled module and everything needed to instantiate it.
pub(crate) struct Code {
    pub engine: Engine,
    pub module: Module,
    pub linker: Arc<Linker<HostState>>,
    pub limits: WasmLimits,
}

/// Increments the engine epoch every [`TICK`] while an operation runs, so
/// the deadline callback can observe cancellation and timeouts even in a
/// module that never calls the host.
fn with_ticker<R>(engine: &Engine, f: impl FnOnce() -> R) -> R {
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(TICK);
                engine.increment_epoch();
            }
        });
        let _guard = Done(&done);
        f()
    })
}

pub(crate) struct Session {
    store: Store<HostState>,
    instance: Instance,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    free: TypedFunc<(i32, i32), ()>,
}

impl Code {
    /// Run one operation in a fresh store and instance (no state survives
    /// between operations). Returns the result and the logs/denials, which
    /// are kept whatever the outcome.
    pub fn run<R>(&self, state: HostState, f: impl FnOnce(&mut Session) -> Result<R, OpError>) -> (Result<R, OpError>, Trace) {
        with_ticker(&self.engine, || {
            let mut store = Store::new(&self.engine, state);
            store.limiter(|s| &mut s.limiter);
            let fuel = self.limits.fuel.unwrap_or(u64::MAX);
            if let Err(e) = store.set_fuel(fuel) {
                let trace = store.into_data().trace();
                return (Err(OpError::Stopped { code: "WASM_TRAP", message: format!("cannot set fuel: {e}") }), trace);
            }
            store.set_epoch_deadline(1);
            store.epoch_deadline_callback(|st| {
                let d = st.data();
                if d.cancel.load(Ordering::Relaxed) {
                    return Err(Error::new(Stop::Cancelled));
                }
                if let Some((at, t)) = d.deadline
                    && Instant::now() >= at
                {
                    return Err(Error::new(Stop::Timeout(t)));
                }
                Ok(UpdateDeadline::Continue(1))
            });
            let mut session = match Session::start(store, self) {
                Ok(s) => s,
                Err((e, store)) => return (Err(e), store.into_data().trace()),
            };
            let r = f(&mut session);
            (r, session.store.into_data().trace())
        })
    }
}

impl Session {
    fn start(mut store: Store<HostState>, code: &Code) -> Result<Self, (OpError, Store<HostState>)> {
        let instance = match code.linker.instantiate(&mut store, &code.module) {
            Ok(i) => i,
            Err(e) => {
                let err = classify(e, store.data());
                return Err((err, store));
            }
        };
        let Some(memory) = instance.get_memory(&mut store, "memory") else { return Err((OpError::abi("module has no 'memory' export"), store)) };
        let alloc = instance.get_typed_func::<i32, i32>(&mut store, "bw_alloc");
        let free = instance.get_typed_func::<(i32, i32), ()>(&mut store, "bw_free");
        match (alloc, free) {
            (Ok(alloc), Ok(free)) => Ok(Self { store, instance, memory, alloc, free }),
            (Err(e), _) | (_, Err(e)) => Err((OpError::abi(format!("bw_alloc/bw_free: {e}")), store)),
        }
    }

    /// Call an export of the module.
    pub fn call<P: WasmParams, R: WasmResults>(&mut self, name: &str, params: P) -> Result<R, OpError> {
        let f = self.instance.get_typed_func::<P, R>(&mut self.store, name).map_err(|e| OpError::abi(format!("{name}: {e}")))?;
        f.call(&mut self.store, params).map_err(|e| classify(e, self.store.data()))
    }

    /// Copy `bytes` into a fresh guest buffer; `(0, 0)` for empty input.
    pub fn put(&mut self, bytes: &[u8]) -> Result<(i32, i32), OpError> {
        if bytes.is_empty() {
            return Ok((0, 0));
        }
        let len = i32::try_from(bytes.len()).map_err(|_| OpError::Stopped { code: "WASM_INPUT_TOO_LARGE", message: format!("{} bytes do not fit the 32-bit ABI", bytes.len()) })?;
        let ptr = self.alloc.call(&mut self.store, len).map_err(|e| classify(e, self.store.data()))?;
        if ptr == 0 {
            return Err(OpError::Stopped { code: "WASM_MEMORY_LIMIT", message: format!("bw_alloc({len}) returned 0") });
        }
        self.memory.write(&mut self.store, ptr as u32 as usize, bytes).map_err(|_| OpError::abi(format!("bw_alloc returned {ptr:#x}, outside linear memory")))?;
        Ok((ptr, len))
    }

    /// Release a host-written input buffer.
    pub fn release(&mut self, (ptr, len): (i32, i32)) -> Result<(), OpError> {
        if len == 0 {
            return Ok(());
        }
        self.free.call(&mut self.store, (ptr, len)).map_err(|e| classify(e, self.store.data()))
    }

    /// Copy a packed result out of guest memory and free it.
    pub fn take(&mut self, packed: i64, what: &str) -> Result<Vec<u8>, OpError> {
        let (ptr, len) = match unpack(packed) {
            Packed::Code(c) => return Err(OpError::Code(c)),
            Packed::Buffer(_, 0) => return Ok(Vec::new()),
            Packed::Buffer(p, n) => (p as usize, n as usize),
        };
        let data = self.memory.data(&self.store);
        let Some(bytes) = ptr.checked_add(len).filter(|end| *end <= data.len()).map(|end| data[ptr..end].to_vec()) else {
            return Err(OpError::abi(format!("{what} result {ptr:#x}+{len} is outside linear memory ({} bytes)", data.len())));
        };
        self.free.call(&mut self.store, (ptr as i32, len as i32)).map_err(|e| classify(e, self.store.data()))?;
        Ok(bytes)
    }
}

/// Map a wasmtime error to an operation error with a stable report code.
pub(crate) fn classify(e: Error, state: &HostState) -> OpError {
    if let Some(stop) = e.downcast_ref::<Stop>() {
        return match stop {
            Stop::Cancelled => OpError::Cancelled,
            Stop::Timeout(_) => OpError::Stopped { code: "WASM_TIMEOUT", message: stop.to_string() },
            Stop::MemoryLimit { .. } | Stop::TableLimit { .. } => OpError::Stopped { code: "WASM_MEMORY_LIMIT", message: stop.to_string() },
            Stop::Abi(m) => OpError::abi(m.clone()),
        };
    }
    if state.cancel.load(Ordering::Relaxed) {
        return OpError::Cancelled;
    }
    let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
    match e.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => OpError::Stopped { code: "WASM_FUEL_EXHAUSTED", message: format!("fuel limit exhausted: {}", chain.join(": ")) },
        _ => OpError::Stopped { code: "WASM_TRAP", message: chain.join(": ") },
    }
}
