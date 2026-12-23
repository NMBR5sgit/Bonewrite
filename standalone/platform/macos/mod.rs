//! macOS: `~/Library/Application Support/<product>`.

use std::path::PathBuf;

pub fn user_data_dir(product: &str) -> Option<PathBuf> {
    super::absolute(std::env::var_os("HOME")).map(|h| h.join("Library").join("Application Support").join(product))
}

/// Nothing to hide: Unix children have no console window of their own.
pub fn background_child(_cmd: &mut std::process::Command) {}

/// `open` opens the folder in Finder.
pub fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new("open").arg(path).spawn()?;
    Ok(())
}

pub fn describe_exit(status: &std::process::ExitStatus) -> String {
    super::unix_exit(status)
}
