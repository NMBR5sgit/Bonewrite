//! `--place-on-grid` end to end through the real binary (ADR-0067): an OBJ
//! cube modelled far below and beside the origin is grounded and centred,
//! the run report records the offset and bounds, the export carries the
//! move, and a second run on the export finds nothing to do.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};

fn bw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_grid_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A 2 × 2 × 2 cube with its lowest point at y = -151, centred at x 10, z -4.
fn under_grid_obj(t: &Tmp) -> String {
    let mut s = String::new();
    for x in [9.0, 11.0] {
        for y in [-151.0, -149.0] {
            for z in [-5.0, -3.0] {
                s.push_str(&format!("v {x} {y} {z}\n"));
            }
        }
    }
    s.push_str("f 1 2 4 3\nf 5 7 8 6\nf 1 5 6 2\nf 3 4 8 7\nf 1 3 7 5\nf 2 6 8 4\n");
    let p = t.p("under.obj");
    std::fs::write(&p, s).unwrap();
    p
}

fn vec3(v: &Value) -> [f64; 3] {
    let a = v.as_array().unwrap_or_else(|| panic!("not an array: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap()]
}

#[test]
fn place_on_grid_grounds_centres_reports_and_exports() {
    let t = Tmp::new("run");
    let src = under_grid_obj(&t);
    let glb = t.p("placed.glb");
    let o = bw(&["--import", &src, "--place-on-grid", "--export", &glb, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "stderr:\n{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let p = &v["place_on_grid"];
    assert_eq!(p["ok"], true, "{p}");
    assert_eq!(p["applied"], true);
    assert_eq!(p["options"], "ground_and_center");
    let d = vec3(&p["offset"]);
    let (lo0, hi0) = (vec3(&p["bounds_before"]["min"]), vec3(&p["bounds_before"]["max"]));
    let (lo, hi) = (vec3(&p["bounds_after"]["min"]), vec3(&p["bounds_after"]["max"]));
    for k in 0..3 {
        assert!((lo[k] - (lo0[k] + d[k])).abs() < 1e-6 && (hi[k] - (hi0[k] + d[k])).abs() < 1e-6, "after = before + offset: {p}");
    }
    assert!(lo[1].abs() < 1e-6, "grounded: {p}");
    assert!((lo[0] + hi[0]).abs() < 1e-6 && (lo[2] + hi[2]).abs() < 1e-6, "centred: {p}");
    assert!(d[1] > 0.0 && d[0] < 0.0 && d[2] > 0.0, "moved up, -x and +z: {p}");
    assert!(p["notes"][0].as_str().unwrap().starts_with("moved everything by"), "{p}");
    assert_eq!(v["exports"][0]["ok"], true);

    // The export carries the move: placing it again does nothing.
    let o = bw(&["--import", &glb, "--place-on-grid"]);
    assert_eq!(o.status.code(), Some(0), "stderr:\n{}", text(&o.stderr));
    let out = text(&o.stdout);
    assert!(out.contains("placed on grid: moved by") && out.contains("(already on the grid)"), "{out}");
}

#[test]
fn place_on_grid_needs_an_import_and_is_refused_on_an_empty_scene() {
    let o = bw(&["--place-on-grid"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    let o = bw(&["--list-profiles", "--place-on-grid"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("--place-on-grid needs an --import"), "{}", text(&o.stderr));

    // Nothing drawn: refused with exit code 10, the export still runs.
    let t = Tmp::new("empty");
    let src = t.p("empty.obj");
    std::fs::write(&src, "# no geometry\n").unwrap();
    let out = t.p("out.bonewrite");
    let o = bw(&["--import", &src, "--place-on-grid", "--export", &out, "--report", "json"]);
    if o.status.code() == Some(3) {
        return; // the OBJ importer refuses an empty file: nothing to place
    }
    assert_eq!(o.status.code(), Some(10), "stderr:\n{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["place_on_grid"]["ok"], false);
    assert_eq!(v["place_on_grid"]["code"], "PLACE_EMPTY");
    assert!(std::path::Path::new(&out).is_file(), "the export still ran");
}
