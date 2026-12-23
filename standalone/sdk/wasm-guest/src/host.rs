//! Host services (import module `bw_host`).
//!
//! | Import | Signature | Notes |
//! |---|---|---|
//! | `log` | `(level: i32, ptr, len)` | UTF-8 message; warnings/errors reach the report |
//! | `progress` | `(fraction: f32, ptr, len)` | 0..1 plus a UTF-8 message |
//! | `is_cancelled` | `() -> i32` | 1 when the user cancelled |
//! | `file_name` | `() -> packed` | name (no directory) of the operation's file |
//! | `read_file` | `(path, path_len) -> packed` | sidecar read: needs `read_files` and a path inside the read roots |
//! | `write_file` | `(path, path_len, data, data_len) -> i32` | extra output: needs `write_files` and a path inside the write roots |
//!
//! Relative paths resolve against the operation's directory (the import
//! file's directory, the export target's directory). The module never sees
//! absolute host paths unless it builds them itself.
//!
//! On a native target (unit tests of guest logic) there is no host: logs
//! are kept in a thread-local list ([`native_logs`]), progress is ignored,
//! nothing is ever cancelled, `file_name` is empty and file access returns
//! `RIG_ERR_UNSUPPORTED`.

#[cfg(target_arch = "wasm32")]
mod imp {
    use crate::envelope::{Packed, unpack};

    #[link(wasm_import_module = "bw_host")]
    unsafe extern "C" {
        #[link_name = "log"]
        fn host_log(level: i32, ptr: *const u8, len: usize);
        #[link_name = "progress"]
        fn host_progress(fraction: f32, ptr: *const u8, len: usize);
        #[link_name = "is_cancelled"]
        fn host_is_cancelled() -> i32;
        #[link_name = "file_name"]
        fn host_file_name() -> i64;
        #[link_name = "read_file"]
        fn host_read_file(ptr: *const u8, len: usize) -> i64;
        #[link_name = "write_file"]
        fn host_write_file(ptr: *const u8, len: usize, data: *const u8, data_len: usize) -> i32;
    }

    /// Take ownership of a buffer the host allocated with `bw_alloc`.
    fn take(v: i64) -> Result<Vec<u8>, i32> {
        match unpack(v) {
            Packed::Code(c) => Err(c),
            Packed::Buffer(_, 0) => Ok(Vec::new()),
            Packed::Buffer(ptr, len) => {
                // SAFETY: the host wrote `len` bytes at `ptr`, allocated by bw_alloc.
                let out = unsafe { std::slice::from_raw_parts(ptr as usize as *const u8, len as usize) }.to_vec();
                crate::rt::free(ptr as i32, len as i32);
                Ok(out)
            }
        }
    }

    pub fn log(level: i32, msg: &str) {
        // SAFETY: valid UTF-8 slice for the duration of the call.
        unsafe { host_log(level, msg.as_ptr(), msg.len()) }
    }
    pub fn progress(fraction: f32, msg: &str) {
        // SAFETY: as above.
        unsafe { host_progress(fraction, msg.as_ptr(), msg.len()) }
    }
    pub fn is_cancelled() -> bool {
        // SAFETY: no arguments.
        unsafe { host_is_cancelled() != 0 }
    }
    pub fn file_name() -> String {
        // SAFETY: no arguments; the result is a host-written buffer.
        let v = unsafe { host_file_name() };
        take(v).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    }
    pub fn read_file(path: &str) -> Result<Vec<u8>, i32> {
        // SAFETY: valid slice for the duration of the call.
        let v = unsafe { host_read_file(path.as_ptr(), path.len()) };
        take(v)
    }
    pub fn write_file(path: &str, data: &[u8]) -> Result<(), i32> {
        // SAFETY: valid slices for the duration of the call.
        let rc = unsafe { host_write_file(path.as_ptr(), path.len(), data.as_ptr(), data.len()) };
        if rc < 0 { Err(rc) } else { Ok(()) }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;

    thread_local! {
        pub(super) static LOGS: RefCell<Vec<(i32, String)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn log(level: i32, msg: &str) {
        LOGS.with(|l| l.borrow_mut().push((level, msg.to_string())));
    }
    pub fn progress(_fraction: f32, _msg: &str) {}
    pub fn is_cancelled() -> bool {
        false
    }
    pub fn file_name() -> String {
        String::new()
    }
    pub fn read_file(_path: &str) -> Result<Vec<u8>, i32> {
        Err(crate::codes::RIG_ERR_UNSUPPORTED)
    }
    pub fn write_file(_path: &str, _data: &[u8]) -> Result<(), i32> {
        Err(crate::codes::RIG_ERR_UNSUPPORTED)
    }
}

/// Log a message (`codes::LOG_*`). Warnings and errors become
/// `PLUGIN_LOG` report entries on the host.
pub fn log(level: i32, msg: &str) {
    imp::log(level, msg)
}
/// Report progress (`fraction` is clamped to 0..1 by the host).
pub fn progress(fraction: f32, msg: &str) {
    imp::progress(fraction, msg)
}
/// True when the user cancelled the operation.
pub fn is_cancelled() -> bool {
    imp::is_cancelled()
}
/// Name (no directory) of the file being imported or exported; empty for
/// scripts.
pub fn file_name() -> String {
    imp::file_name()
}
/// Read a sidecar file (relative to the import file's directory). Errors are
/// `RIG_ERR_*` codes; a denial is also recorded as `CAPABILITY_DENIED`.
pub fn read_file(path: &str) -> Result<Vec<u8>, i32> {
    imp::read_file(path)
}
/// Write an extra output file (relative to the export target's directory).
pub fn write_file(path: &str, data: &[u8]) -> Result<(), i32> {
    imp::write_file(path, data)
}

/// Native target only: take the messages logged on this thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn native_logs() -> Vec<(i32, String)> {
    imp::LOGS.with(|l| std::mem::take(&mut *l.borrow_mut()))
}
