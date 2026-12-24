//! Texture file helpers shared by the PLY reader and writer: untrusted-path
//! validation, media types and deterministic file names.

/// Validate an image path taken from a file and normalise it to forward
/// slashes. Absolute paths, drive letters, URLs and `..` components are
/// rejected: images are resolved relative to the file that names them only.
pub(crate) fn safe_rel(name: &str) -> Result<String, &'static str> {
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
    if s.starts_with('/') {
        return Err("absolute path");
    }
    let mut parts = Vec::new();
    for c in s.split('/') {
        match c {
            "" | "." => {}
            ".." => return Err("path escapes the model directory"),
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        return Err("empty path");
    }
    Ok(parts.join("/"))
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
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return "image/webp";
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if data.starts_with(b"BM") {
        return "image/bmp";
    }
    match ext_of(name).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("tga") => "image/x-tga",
        Some("tif" | "tiff") => "image/tiff",
        Some("dds") => "image/vnd-ms.dds",
        Some("ktx2") => "image/ktx2",
        _ => "",
    }
}

/// File extension for an image (media type first, then the bytes).
pub(crate) fn ext_for(mime: &str, data: &[u8]) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/x-tga" => "tga",
        "image/tiff" => "tif",
        "image/vnd-ms.dds" => "dds",
        "image/ktx2" => "ktx2",
        _ => match mime_for("", data) {
            "" => "bin",
            m => ext_for(m, &[]),
        },
    }
}

/// A file-name-safe form of an image name: a known image extension is
/// dropped, anything outside `[A-Za-z0-9_-]` becomes `_`, at most 40 chars.
pub(crate) fn sanitize_stem(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = match ext_of(file) {
        Some(e) if !mime_for(file, &[]).is_empty() && !e.is_empty() => &file[..file.len() - e.len() - 1],
        _ => file,
    };
    let s: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    if s.is_empty() { "image".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_paths() {
        assert_eq!(safe_rel("a.png").as_deref(), Ok("a.png"));
        assert_eq!(safe_rel(".\\tex\\a b.png").as_deref(), Ok("tex/a b.png"));
        for bad in ["../a.png", "a/../../b.png", "/etc/x", "C:\\x.png", "C:x.png", "http://h/x.png", "file:x.png", "", "  ", "a\u{1}.png", "\\\\srv\\share\\x.png"] {
            assert!(safe_rel(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_and_types() {
        assert_eq!(mime_for("x.bin", b"\x89PNG\r\n\x1a\nzz"), "image/png");
        assert_eq!(mime_for("x.TGA", b"zz"), "image/x-tga");
        assert_eq!(mime_for("x", b"zz"), "");
        assert_eq!(ext_for("", &[0xFF, 0xD8, 0xFF, 0]), "jpg");
        assert_eq!(ext_for("", b"zz"), "bin");
        assert_eq!(sanitize_stem("dir/Body Color.png"), "Body_Color");
        assert_eq!(sanitize_stem("..."), "___");
        assert_eq!(sanitize_stem(""), "image");
    }
}
