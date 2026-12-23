//! Host services exposed through `RigHost` (logging, allocator,
//! cancellation, progress, capability-gated file I/O).
//!
//! The ABI service functions carry no context argument (contract), so the
//! host keeps exactly one active operation per process: `OpScope` holds a
//! process-wide serialization lock for the whole plugin call and installs
//! the operation context read by the service functions (ADR-0010).
//! Service functions may be called from any plugin thread.

use std::alloc::{Layout, alloc, dealloc};
use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bw_plugin_abi::sdk::cstr_arg;
use bw_plugin_abi::*;

/// Largest file a plugin may read through the host (2 GiB).
pub const MAX_READ_BYTES: u64 = 2 << 30;

pub type ProgressCallback = Box<dyn FnMut(f32, &str) + Send>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Granted {
    pub read_files: bool,
    pub write_files: bool,
}

pub(crate) struct OpCtx {
    pub granted: Granted,
    /// Canonical directories (recursive) the plugin may read / write.
    pub read_roots: Vec<PathBuf>,
    pub write_roots: Vec<PathBuf>,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<ProgressCallback>,
    pub logs: Vec<(i32, String)>,
    pub denied: Vec<String>,
}

static OP_SERIAL: Mutex<()> = Mutex::new(());
static OP: Mutex<Option<OpCtx>> = Mutex::new(None);

fn op() -> MutexGuard<'static, Option<OpCtx>> {
    OP.lock().unwrap_or_else(|e| e.into_inner())
}

/// RAII scope of one plugin operation.
pub(crate) struct OpScope {
    _serial: MutexGuard<'static, ()>,
}

impl OpScope {
    pub fn begin(ctx: OpCtx) -> Self {
        let serial = OP_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *op() = Some(ctx);
        Self { _serial: serial }
    }
    /// End the operation and return the collected (logs, denied accesses).
    pub fn finish(self) -> (Vec<(i32, String)>, Vec<String>) {
        let ctx = op().take();
        ctx.map(|c| (c.logs, c.denied)).unwrap_or_default()
    }
}

impl Drop for OpScope {
    fn drop(&mut self) {
        op().take();
    }
}

/// Call `f`, never letting a host panic unwind into plugin code.
pub(crate) fn shield<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

// ---------------------------------------------------------------- services

pub(crate) extern "C" fn host_log(level: i32, message: *const c_char) {
    shield((), || {
        // SAFETY: plugin passes a NUL-terminated string or null.
        let msg = unsafe { bw_plugin_abi::sdk::cstr_owned(message) };
        if let Some(c) = op().as_mut() {
            c.logs.push((level.clamp(RIG_LOG_DEBUG, RIG_LOG_ERROR), msg));
        }
    })
}

const HDR: usize = 16;

pub(crate) extern "C" fn host_alloc(size: usize) -> *mut c_void {
    shield(std::ptr::null_mut(), || {
        let Some(total) = size.checked_add(HDR) else { return std::ptr::null_mut() };
        let Ok(layout) = Layout::from_size_align(total, HDR) else { return std::ptr::null_mut() };
        // SAFETY: layout has non-zero size.
        let base = unsafe { alloc(layout) };
        if base.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: base is valid for HDR bytes, 16-aligned.
        unsafe {
            (base as *mut usize).write(size);
            base.add(HDR) as *mut c_void
        }
    })
}

pub(crate) extern "C" fn host_free(ptr: *mut c_void) {
    shield((), || {
        if ptr.is_null() {
            return;
        }
        // SAFETY: ptr was returned by host_alloc (contract).
        unsafe {
            let base = (ptr as *mut u8).sub(HDR);
            let size = (base as *const usize).read();
            dealloc(base, Layout::from_size_align_unchecked(size + HDR, HDR));
        }
    })
}

pub(crate) extern "C" fn host_is_cancelled() -> i32 {
    shield(0, || op().as_ref().is_some_and(|c| c.cancel.load(Ordering::Relaxed)) as i32)
}

pub(crate) extern "C" fn host_progress(fraction: f32, message: *const c_char) {
    shield((), || {
        // SAFETY: NUL-terminated or null.
        let msg = unsafe { bw_plugin_abi::sdk::cstr_owned(message) };
        let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        if let Some(cb) = op().as_mut().and_then(|c| c.progress.as_mut()) {
            cb(f, &msg);
        }
    })
}

fn within(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| path.starts_with(r))
}

fn deny(c: &mut OpCtx, what: String) -> i32 {
    c.denied.push(what);
    RIG_ERR_PERMISSION
}

pub(crate) extern "C" fn host_read_file(path: *const c_char, out_data: *mut *mut u8, out_len: *mut usize) -> i32 {
    shield(RIG_ERR_INTERNAL, || {
        if out_data.is_null() || out_len.is_null() {
            return RIG_ERR_INVALID;
        }
        // SAFETY: valid out pointers checked above.
        unsafe {
            *out_data = std::ptr::null_mut();
            *out_len = 0;
        }
        // SAFETY: NUL-terminated or null.
        let Some(p) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        let mut guard = op();
        let Some(c) = guard.as_mut() else { return RIG_ERR_PERMISSION };
        if !c.granted.read_files {
            return deny(c, format!("read_files not granted (read {p})"));
        }
        let Ok(canon) = std::fs::canonicalize(p) else { return RIG_ERR_NOT_FOUND };
        if !within(&canon, &c.read_roots) {
            return deny(c, format!("read outside allowed directories: {p}"));
        }
        drop(guard);
        let Ok(meta) = std::fs::metadata(&canon) else { return RIG_ERR_IO };
        if !meta.is_file() {
            return RIG_ERR_NOT_FOUND;
        }
        if meta.len() > MAX_READ_BYTES {
            return RIG_ERR_IO;
        }
        let Ok(bytes) = std::fs::read(&canon) else { return RIG_ERR_IO };
        if bytes.is_empty() {
            return RIG_OK;
        }
        let dst = host_alloc(bytes.len()) as *mut u8;
        if dst.is_null() {
            return RIG_ERR_INTERNAL;
        }
        // SAFETY: dst valid for bytes.len(); out pointers checked.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            *out_data = dst;
            *out_len = bytes.len();
        }
        RIG_OK
    })
}

pub(crate) extern "C" fn host_write_file(path: *const c_char, data: *const u8, len: usize) -> i32 {
    shield(RIG_ERR_INTERNAL, || {
        // SAFETY: NUL-terminated or null.
        let Some(p) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        if data.is_null() && len > 0 {
            return RIG_ERR_INVALID;
        }
        let mut guard = op();
        let Some(c) = guard.as_mut() else { return RIG_ERR_PERMISSION };
        if !c.granted.write_files {
            return deny(c, format!("write_files not granted (write {p})"));
        }
        let target = Path::new(p);
        let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { return RIG_ERR_INVALID };
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        let Ok(canon_parent) = std::fs::canonicalize(parent) else { return RIG_ERR_NOT_FOUND };
        let canon = canon_parent.join(name);
        if !within(&canon, &c.write_roots) {
            return deny(c, format!("write outside allowed directories: {p}"));
        }
        drop(guard);
        if canon.is_dir() {
            return RIG_ERR_INVALID;
        }
        // SAFETY: data valid for len (contract), checked non-null when len > 0.
        let bytes = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
        match std::fs::write(&canon, bytes) {
            Ok(()) => RIG_OK,
            Err(_) => RIG_ERR_IO,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_free_roundtrip_and_edges() {
        let p = host_alloc(100) as *mut u8;
        assert!(!p.is_null());
        assert_eq!(p as usize % 16, 0);
        // SAFETY: 100 bytes allocated.
        unsafe { std::ptr::write_bytes(p, 0xAB, 100) };
        host_free(p as *mut c_void);
        host_free(std::ptr::null_mut());
        assert!(host_alloc(usize::MAX).is_null());
        let z = host_alloc(0);
        assert!(!z.is_null());
        host_free(z);
    }

    #[test]
    fn services_without_operation_are_inert() {
        // No active op: logging/progress are no-ops, I/O is refused.
        let _serial = OP_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        host_log(RIG_LOG_INFO, c"x".as_ptr());
        host_progress(0.5, std::ptr::null());
        assert_eq!(host_is_cancelled(), 0);
        let (mut d, mut n) = (std::ptr::null_mut(), 0usize);
        assert_eq!(host_read_file(c"Cargo.toml".as_ptr(), &mut d, &mut n), RIG_ERR_PERMISSION);
        assert_eq!(host_read_file(c"Cargo.toml".as_ptr(), std::ptr::null_mut(), &mut n), RIG_ERR_INVALID);
        assert_eq!(host_write_file(c"x.bin".as_ptr(), std::ptr::null(), 0), RIG_ERR_PERMISSION);
    }
}
