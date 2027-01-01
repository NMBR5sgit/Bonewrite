//! The motion library (ADR-0084): one folder, `<user data dir>/motions`,
//! where every motion file the Retarget panel loads is kept, and where its
//! Browse… dialog opens.
//!
//! * A file outside the library is copied in; the original is never touched.
//! * The same file loaded again (same name, same bytes) reuses its copy. A
//!   different file with a name already taken becomes `name (2).ext`,
//!   `name (3).ext` and so on.
//! * A file already in the library is used where it is.
//! * A `.gltf` refers to side files (`.bin` buffers, images) by relative
//!   URI, so it is kept in its own folder `motions/<stem>/` with those files
//!   at the same relative paths. Every other format is one file.
//! * [`list`] finds the motions in the library for the Retarget panel's
//!   list, where a click loads one (amendment 2).

use std::path::{Component, Path, PathBuf};

/// Folder name inside the user data directory.
pub const MOTION_LIBRARY_DIR: &str = "motions";

/// Extensions an importer reads that never carry a motion: images and
/// plain mesh formats. [`list`] leaves them out.
pub const NOT_MOTIONS: [&str; 12] = ["png", "jpg", "jpeg", "webp", "gif", "bmp", "tga", "obj", "stl", "ply", "off", "mtl"];

/// Folder levels below the library that [`list`] looks into.
pub const LIST_DEPTH: usize = 4;

/// The motion files in `lib` and up to [`LIST_DEPTH`] folders below it:
/// files with one of `exts` (lower case, no dot) that are not in
/// [`NOT_MOTIONS`], sorted by their path inside the library (case
/// insensitive). A missing library lists nothing.
pub fn list(lib: &Path, exts: &[String]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, exts: &[String], out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < LIST_DEPTH {
                    walk(&p, depth + 1, exts, out);
                }
                continue;
            }
            let ext = p.extension().map(|x| x.to_string_lossy().to_ascii_lowercase());
            if ext.as_deref().is_some_and(|x| exts.iter().any(|e| e == x) && !NOT_MOTIONS.contains(&x)) {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(lib, 0, exts, &mut out);
    out.sort_by_key(|p| display_name(lib, p).to_lowercase());
    out
}

/// `p` as shown in the list: its path inside `lib`, folders joined by `/`.
pub fn display_name(lib: &Path, p: &Path) -> String {
    let rel = p.strip_prefix(lib).unwrap_or(p);
    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// Copy `src` into `lib` (see the module docs) and return the path to load
/// from. `lib` is created when missing.
pub fn keep(lib: &Path, src: &Path) -> Result<PathBuf, String> {
    if inside(lib, src) {
        return Ok(src.to_path_buf());
    }
    let name = src.file_name().ok_or_else(|| format!("{} has no file name", src.display()))?;
    let name = Path::new(name);
    let stem = name.file_stem().map_or_else(|| "motion".into(), |s| s.to_string_lossy().into_owned());
    let ext = name.extension().map(|e| e.to_string_lossy().into_owned());
    let gltf = ext.as_deref().is_some_and(|e| e.eq_ignore_ascii_case("gltf"));
    // Files relative to the source's folder: the file itself, then (glTF)
    // its side files.
    let mut files = vec![PathBuf::from(name)];
    if gltf {
        files.extend(gltf_side_files(src)?);
    }
    let from_dir = src.parent().unwrap_or(Path::new(""));
    for n in 1u32.. {
        let label = if n == 1 { stem.clone() } else { format!("{stem} ({n})") };
        let file = match &ext {
            Some(e) => format!("{label}.{e}"),
            None => label.clone(),
        };
        // Where each of `files` goes for this candidate name.
        let (dir, main) = if gltf { (lib.join(&label), lib.join(&label).join(name)) } else { (lib.to_path_buf(), lib.join(&file)) };
        let targets: Vec<PathBuf> = files.iter().enumerate().map(|(i, f)| if i == 0 { main.clone() } else { dir.join(f) }).collect();
        let taken = if gltf { dir.exists() } else { main.exists() };
        if !taken {
            for (f, t) in files.iter().zip(&targets) {
                if let Some(p) = t.parent() {
                    std::fs::create_dir_all(p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
                }
                std::fs::copy(from_dir.join(f), t).map_err(|e| format!("cannot copy {} to {}: {e}", from_dir.join(f).display(), t.display()))?;
            }
            return Ok(main);
        }
        if files.iter().zip(&targets).all(|(f, t)| same_bytes(&from_dir.join(f), t)) {
            return Ok(main);
        }
    }
    unreachable!("u32 names run out")
}

/// `p` is inside `dir` (both resolved when they exist).
fn inside(dir: &Path, p: &Path) -> bool {
    let canon = |x: &Path| std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
    canon(p).starts_with(canon(dir))
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// The relative side files a `.gltf` names in `buffers[].uri` and
/// `images[].uri` (not `data:` URIs), percent-decoded. A URI that leaves the
/// file's folder (`..`, absolute, a scheme) is an error: copying it could not
/// keep the same relative path.
fn gltf_side_files(src: &Path) -> Result<Vec<PathBuf>, String> {
    let text = std::fs::read_to_string(src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{} is not glTF JSON: {e}", src.display()))?;
    let mut out = Vec::new();
    for key in ["buffers", "images"] {
        for item in json.get(key).and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(uri) = item.get("uri").and_then(|u| u.as_str()) else { continue };
            if uri.starts_with("data:") {
                continue;
            }
            let rel = PathBuf::from(percent_decode(uri));
            if uri.contains("://") || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(format!("{} refers to {uri} outside its folder; it cannot be kept in the motion library", src.display()));
            }
            if !out.contains(&rel) {
                out.push(rel);
            }
        }
    }
    Ok(out)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = std::str::from_utf8(&b[i + 1..i + 3]).map_err(|_| ()).and_then(|h| u8::from_str_radix(h, 16).map_err(|_| ()))
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bw_motion_lib_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_file_is_copied_once_and_a_different_file_with_the_same_name_gets_a_number() {
        let root = tmp("copy");
        let (lib, a, b) = (root.join("lib"), root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("Walk.bvh"), "one").unwrap();
        std::fs::write(b.join("Walk.bvh"), "two").unwrap();
        let k1 = keep(&lib, &a.join("Walk.bvh")).unwrap();
        assert_eq!(k1, lib.join("Walk.bvh"), "the library is created and the file copied in");
        assert_eq!(std::fs::read_to_string(&k1).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(a.join("Walk.bvh")).unwrap(), "one", "the original is untouched");
        assert_eq!(keep(&lib, &a.join("Walk.bvh")).unwrap(), k1, "the same file again reuses its copy");
        let k2 = keep(&lib, &b.join("Walk.bvh")).unwrap();
        assert_eq!(k2, lib.join("Walk (2).bvh"));
        assert_eq!(std::fs::read_to_string(&k2).unwrap(), "two");
        assert_eq!(keep(&lib, &b.join("Walk.bvh")).unwrap(), k2, "and that one is found again too");
        assert_eq!(keep(&lib, &k1).unwrap(), k1, "a library file is used where it is");
        assert_eq!(std::fs::read_dir(&lib).unwrap().count(), 2, "no other copies");
    }

    #[test]
    fn a_gltf_keeps_its_side_files_in_its_own_folder() {
        let root = tmp("gltf");
        let (lib, src) = (root.join("lib"), root.join("src"));
        std::fs::create_dir_all(src.join("tex")).unwrap();
        std::fs::write(src.join("My Walk.gltf"), r#"{"buffers":[{"uri":"My%20Walk.bin"},{"uri":"data:application/octet-stream;base64,AA=="}],"images":[{"uri":"tex/skin.png"}]}"#).unwrap();
        std::fs::write(src.join("My Walk.bin"), [1u8, 2, 3]).unwrap();
        std::fs::write(src.join("tex/skin.png"), [9u8]).unwrap();
        let k = keep(&lib, &src.join("My Walk.gltf")).unwrap();
        assert_eq!(k, lib.join("My Walk").join("My Walk.gltf"));
        assert_eq!(std::fs::read(lib.join("My Walk/My Walk.bin")).unwrap(), [1, 2, 3], "the decoded buffer URI is copied beside it");
        assert_eq!(std::fs::read(lib.join("My Walk/tex/skin.png")).unwrap(), [9], "at the same relative path");
        assert_eq!(keep(&lib, &src.join("My Walk.gltf")).unwrap(), k, "reused");
        std::fs::write(src.join("My Walk.bin"), [4u8]).unwrap();
        assert_eq!(keep(&lib, &src.join("My Walk.gltf")).unwrap(), lib.join("My Walk (2)").join("My Walk.gltf"), "a changed side file is a different motion");
        std::fs::write(src.join("up.gltf"), r#"{"buffers":[{"uri":"../x.bin"}]}"#).unwrap();
        assert!(keep(&lib, &src.join("up.gltf")).unwrap_err().contains("outside its folder"));
    }
}
