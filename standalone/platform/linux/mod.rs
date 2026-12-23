//! Linux and other Unix: XDG Base Directory specification
//! (`$XDG_DATA_HOME`, else `~/.local/share`), lower-case directory name.

use std::path::PathBuf;

pub fn user_data_dir(product: &str) -> Option<PathBuf> {
    super::absolute(std::env::var_os("XDG_DATA_HOME"))
        .or_else(|| super::absolute(std::env::var_os("HOME")).map(|h| h.join(".local").join("share")))
        .map(|d| d.join(product.to_lowercase()))
}

/// Nothing to hide: Unix children have no console window of their own.
pub fn background_child(_cmd: &mut std::process::Command) {}

/// `xdg-open` opens the folder in the desktop's file manager.
pub fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new("xdg-open").arg(path).spawn()?;
    Ok(())
}

pub fn describe_exit(status: &std::process::ExitStatus) -> String {
    super::unix_exit(status)
}
