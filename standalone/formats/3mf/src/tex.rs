//! Texture path and media-type helpers: untrusted-path validation for
//! `texture2d@path` and the image type of a texture part.

/// Validate a texture part name taken from a model and strip its single
/// leading `/` (part names are absolute inside the package). URLs, drive
/// paths, `..` components, control characters and any further absolute
/// form (`//x`, `\\srv\x`) are rejected.
pub(crate) fn safe_part(name: &str) -> Result<String, &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("empty path");
    }
    if name.chars().any(char::is_control) {
        return Err("control character in path");
    }
    let s = name.replace('\\', "/");
    if s.contains(':') {
        return Err("URL, drive or stream path");
    }
    let s = s.strip_prefix('/').unwrap_or(&s);
    if s.starts_with('/') {
        return Err("network or doubled absolute path");
    }
    let mut parts = Vec::new();
    for c in s.split('/') {
        match c {
            "" | "." => {}
            ".." => return Err("path escapes the package"),
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        return Err("empty path");
    }
    let joined = parts.join("/");
    // A percent-encoded `..` is decoded by the part-name lookup.
    if joined.to_ascii_lowercase().contains("%2e") {
        return Err("percent-encoded dot in path");
    }
    Ok(joined)
}

fn ext_of(name: &str) -> Option<&str> {
    let file = name.rsplit(['/', '\\']).next()?;
    let i = file.rfind('.')?;
    (i > 0 && i + 1 < file.len()).then(|| &file[i + 1..])
}

/// Media type from the leading bytes, else from the file extension, else "".
pub(crate) fn mime_for(name: &str, data: &[u8]) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    match ext_of(name).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_paths() {
        assert_eq!(safe_part("/3D/Textures/a.png").as_deref(), Ok("3D/Textures/a.png"));
        assert_eq!(safe_part("3D\\Textures\\a b.png").as_deref(), Ok("3D/Textures/a b.png"));
        for bad in ["../a.png", "/3D/../../b.png", "//srv/x.png", "C:\\x.png", "http://h/x.png", "", "  ", "a\u{1}.png", "\\\\srv\\share\\x.png", "/3D/%2e%2e/x.png"] {
            assert!(safe_part(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn types() {
        assert_eq!(mime_for("x.bin", b"\x89PNG\r\n\x1a\nzz"), "image/png");
        assert_eq!(mime_for("x.JPG", b"zz"), "image/jpeg");
        assert_eq!(mime_for("x", b"zz"), "");
    }
}
