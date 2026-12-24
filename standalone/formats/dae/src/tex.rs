//! Texture file helpers: untrusted-path validation, media types and the
//! hex image payloads of COLLADA 1.5 / 1.4 `<image>` elements.

/// Percent-decode `%XX` escapes (invalid escapes and non-UTF-8 results are
/// kept as written).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Validate an `<init_from>` path and normalise it to forward slashes.
/// Absolute paths, drive letters, URLs (including `file:`) and `..`
/// components are rejected: images are resolved relative to the `.dae` only.
pub(crate) fn safe_rel(name: &str) -> Result<String, &'static str> {
    let name = unescape(name.trim());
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
        _ => "",
    }
}

/// Decode a whitespace-separated hex string; `None` for an odd digit count
/// or a non-hex character.
pub(crate) fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|p| Some(hex_val(p[0])? * 16 + hex_val(p[1])?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_paths() {
        assert_eq!(safe_rel("a.png").as_deref(), Ok("a.png"));
        assert_eq!(safe_rel(".\\tex\\a%20b.png").as_deref(), Ok("tex/a b.png"));
        for bad in [
            "../a.png",
            "a/../../b.png",
            "%2e%2e/a.png",
            "/etc/x",
            "C:\\x.png",
            "file:///x.png",
            "http://h/x.png",
            "",
            "a%00.png",
            "\\\\srv\\share\\x.png",
        ] {
            assert!(safe_rel(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn types_and_hex() {
        assert_eq!(mime_for("x.bin", b"\x89PNG\r\n\x1a\nzz"), "image/png");
        assert_eq!(mime_for("x.TGA", b"zz"), "image/x-tga");
        assert_eq!(mime_for("x", b"zz"), "");
        assert_eq!(hex_decode("89 50\n4e"), Some(vec![0x89, 0x50, 0x4e]));
        assert_eq!(hex_decode("8"), None);
        assert_eq!(hex_decode("zz"), None);
    }
}
