//! Embeds the Bonewrite icon and a version-info resource into the Windows
//! executables (M10 installers, ADR-0038). No-op on non-Windows targets:
//! `CARGO_CFG_TARGET_OS` is set by cargo to the *target* os, so Linux and
//! macOS builds skip everything and stay green.
//!
//! Uses the Windows SDK resource compiler `rc.exe` (no extra crate). If
//! `rc.exe` cannot be found, a `cargo:warning` is emitted and the build
//! continues without the resource: a dev machine without the SDK should not
//! fail. The packaging scripts fail if a shipped exe lacks the icon, so a
//! missing icon can never reach a release silently. If `rc.exe` is found but
//! fails to compile the resource, the build fails.

use std::path::PathBuf;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!(
            "cargo:warning=Windows SDK rc.exe not found; skipping icon/version resource \
             (the packaging script fails if the shipped exe lacks the icon)"
        );
        return;
    };
    let ico = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/branding/icons/bonewrite.ico");
    if !ico.exists() {
        println!("cargo:warning={} missing; skipping icon resource", ico.display());
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION is set by cargo");
    let (file_version, version_string) = four_part(&version);
    let (description, original_filename) = match std::env::var("CARGO_PKG_NAME").unwrap().as_str() {
        "bw_cli" => ("Bonewrite command line", "bonewrite.exe"),
        "bw_app_ui" => ("Bonewrite Studio", "bonewrite-studio.exe"),
        "bw_worker" => ("Bonewrite plugin worker", "bonewrite-worker.exe"),
        "bw_mcp" => ("Bonewrite MCP server", "bonewrite-mcp.exe"),
        other => panic!("unexpected package name {other}"),
    };
    let ico_path = ico.to_string_lossy().replace('\\', "/");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let rc_file = out_dir.join("bonewrite.rc");
    let res_file = out_dir.join("bonewrite.res");
    // Resource id 1 for both: VERSIONINFO and ICON are different resource
    // types, so the numeric ids may coincide. Language 0x0409 (English, US),
    // codepage 1200 (UTF-16). Strings in VALUE are null-terminated.
    std::fs::write(
        &rc_file,
        format!(
            r#"1 VERSIONINFO
FILEVERSION {file_version}
PRODUCTVERSION {file_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Lee Weaver\0"
            VALUE "FileDescription", "{description}\0"
            VALUE "FileVersion", "{version_string}\0"
            VALUE "InternalName", "Bonewrite\0"
            VALUE "OriginalFilename", "{original_filename}\0"
            VALUE "ProductName", "Bonewrite\0"
            VALUE "ProductVersion", "{version_string}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END

1 ICON "{ico_path}"
"#
        ),
    )
    .expect("write .rc");
    let status = std::process::Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", rc.display()));
    if !status.success() {
        panic!("rc.exe failed (exit {})", status.code().unwrap_or(-1));
    }
    println!("cargo:rustc-link-arg={}", res_file.display());
    println!("cargo:rerun-if-changed={}", ico.display());
}

/// Locates the newest `rc.exe` under the installed Windows SDKs, preferring
/// x64. Returns `None` when no SDK is installed.
fn find_rc() -> Option<PathBuf> {
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for base in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let Ok(entries) = std::fs::read_dir(base) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rc) = sdk_rc(&entry.path()) else { continue };
            let version: Vec<u32> = name
                .split('.')
                .filter_map(|p| p.parse().ok())
                .collect();
            if version.is_empty() {
                continue;
            }
            if best.as_ref().is_none_or(|(b, _)| version > *b) {
                best = Some((version, rc));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn sdk_rc(sdk_version_dir: &std::path::Path) -> Option<PathBuf> {
    for arch in ["x64", "x86"] {
        let rc = sdk_version_dir.join(arch).join("rc.exe");
        if rc.exists() {
            return Some(rc);
        }
    }
    None
}

/// Turns "1.0.0" into ("1,0,0,0", "1.0.0.0"); longer versions are truncated,
/// shorter ones padded with zeros.
fn four_part(version: &str) -> (String, String) {
    let mut parts: Vec<u32> = version
        .split('.')
        .filter_map(|p| p.parse().ok())
        .take(4)
        .collect();
    while parts.len() < 4 {
        parts.push(0);
    }
    (
        parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(","),
        parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("."),
    )
}