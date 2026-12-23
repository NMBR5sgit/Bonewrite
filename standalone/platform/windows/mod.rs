//! Windows: per-user, non-roaming application data (`%LOCALAPPDATA%`).
//! Recovery files and undo journals are machine-local and can be large, so
//! they must not roam with the profile.

use std::path::PathBuf;

pub fn user_data_dir(product: &str) -> Option<PathBuf> {
    super::absolute(std::env::var_os("LOCALAPPDATA"))
        .or_else(|| super::absolute(std::env::var_os("USERPROFILE")).map(|h| h.join("AppData").join("Local")))
        .map(|d| d.join(product))
}

/// `CREATE_NO_WINDOW`: a console child of the GUI must not open a console.
pub fn background_child(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Explorer opens the folder and exits non-zero even on success, so only
/// the spawn matters (ADR-0034).
pub fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new("explorer").arg(path).spawn()?;
    Ok(())
}

/// Windows has no signals; abnormal ends are NTSTATUS exit codes.
pub fn describe_exit(status: &std::process::ExitStatus) -> String {
    let Some(code) = status.code() else { return status.to_string() };
    let u = code as u32;
    if u < 0x8000_0000 {
        return format!("exit code {code}");
    }
    let name = match u {
        0xC000_0005 => " STATUS_ACCESS_VIOLATION",
        0xC000_001D => " STATUS_ILLEGAL_INSTRUCTION",
        0xC000_0094 => " STATUS_INTEGER_DIVIDE_BY_ZERO",
        0xC000_00FD => " STATUS_STACK_OVERFLOW",
        0xC000_0409 => " STATUS_STACK_BUFFER_OVERRUN (fail-fast, e.g. abort())",
        0xC000_0374 => " STATUS_HEAP_CORRUPTION",
        0xC000_013A => " STATUS_CONTROL_C_EXIT",
        0x8000_0003 => " STATUS_BREAKPOINT",
        _ => "",
    };
    format!("NTSTATUS {u:#010X}{name}")
}
