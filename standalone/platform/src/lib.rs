//! OS-specific services behind one portable API (ADR-0013). Each OS lives in
//! its own directory next to `src/`: `windows/`, `linux/`, `macos/`.

use std::path::PathBuf;

#[cfg(windows)]
#[path = "../windows/mod.rs"]
mod os;

#[cfg(target_os = "macos")]
#[path = "../macos/mod.rs"]
mod os;

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "../linux/mod.rs"]
mod os;

/// Environment variable that overrides the per-user data directory
/// (portable installs, tests, CI).
pub const DATA_DIR_ENV: &str = "BONEWRITE_DATA_DIR";

/// Per-user data directory for Bonewrite (recovery files, settings, user
/// plugins). `BONEWRITE_DATA_DIR` wins when set and non-empty. `None` when
/// the OS gives no usable home location.
pub fn user_data_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    os::user_data_dir(bw_core::naming::PRODUCT)
}

/// Crash reports live in `<user data dir>/crashes` (ADR-0034).
pub fn crash_dir() -> Option<PathBuf> {
    user_data_dir().map(|d| d.join(bw_core::naming::CRASH_DIR))
}

/// Open a folder in the OS file manager (Explorer / Finder / xdg-open).
pub fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    os::open_folder(path)
}

/// Prepare a helper child process (the plugin worker, ADR-0029) to run in the
/// background: on Windows it gets no console window of its own.
pub fn background_child(cmd: &mut std::process::Command) {
    os::background_child(cmd)
}

/// Human-readable end of a child process: the exit code, the NTSTATUS name
/// on Windows, the signal on Unix.
pub fn describe_exit(status: &std::process::ExitStatus) -> String {
    os::describe_exit(status)
}

#[cfg(unix)]
fn unix_exit(status: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(c), _) => format!("exit code {c}"),
        (None, Some(s)) => {
            let name = match s {
                4 => " SIGILL",
                6 => " SIGABRT",
                7 => " SIGBUS",
                8 => " SIGFPE",
                9 => " SIGKILL",
                11 => " SIGSEGV",
                15 => " SIGTERM",
                _ => "",
            };
            format!("killed by signal {s}{name}{}", if status.core_dumped() { " (core dumped)" } else { "" })
        }
        (None, None) => status.to_string(),
    }
}

/// Absolute paths only: a relative value from the environment would make
/// data land wherever the process happens to run.
fn absolute(v: Option<std::ffi::OsString>) -> Option<PathBuf> {
    v.map(PathBuf::from).filter(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_is_absolute_and_named_for_the_product() {
        // Not overridden in the test environment unless CI sets it.
        if std::env::var_os(DATA_DIR_ENV).is_none() {
            let d = user_data_dir().expect("a user data dir on developer machines and CI");
            assert!(d.is_absolute(), "{}", d.display());
            assert!(d.to_string_lossy().to_lowercase().contains("bonewrite"), "{}", d.display());
        }
    }

    #[test]
    fn relative_environment_values_are_ignored() {
        assert_eq!(absolute(Some("relative/dir".into())), None);
        assert_eq!(absolute(None), None);
        let abs = std::env::temp_dir();
        assert_eq!(absolute(Some(abs.clone().into_os_string())), Some(abs));
    }
}
