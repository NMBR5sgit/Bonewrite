//! ADR-0066 acceptance test 9: with no `--suggest`, `--propose all` output
//! is unchanged. The golden files were recorded before the learned intake
//! existed. They hold a platform-independent projection of the JSON report
//! (proposal ids, kinds, levels and labels, and each analyser's reason for
//! proposing nothing), not full-precision floats.
//!
//! Regenerate only on purpose: `BW_UPDATE_GOLDEN=1 cargo test -p bw_cli --test propose_golden`.

use bw_cli::{EXIT_OK, run};
use serde_json::Value;
use std::path::PathBuf;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name).to_string_lossy().into_owned()
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}

/// `s` with every decimal number (digits, a point, digits) replaced by `#`,
/// so measured values printed in labels and reasons cannot make the golden
/// platform-dependent. Whole numbers (bone and part counts) are kept.
fn mask(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_digit() {
            let mut j = i;
            while j < c.len() && c[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < c.len() && c[j] == '.' && c[j + 1].is_ascii_digit() {
                j += 1;
                while j < c.len() && c[j].is_ascii_digit() {
                    j += 1;
                }
                out.push('#');
            } else {
                out.extend(&c[i..j]);
            }
            i = j;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// The run's proposals and failures, one line each.
fn projection(report: &Value) -> String {
    projection_raw(report).lines().map(mask).collect::<Vec<_>>().join("\n") + "\n"
}

fn projection_raw(report: &Value) -> String {
    let mut lines = Vec::new();
    for (r, run) in report["automation"]["runs"].as_array().into_iter().flatten().enumerate() {
        lines.push(format!("run {r}"));
        for p in run["proposals"].as_array().into_iter().flatten() {
            lines.push(format!(
                "proposal {} {} {} {}",
                p["id"].as_str().unwrap_or("?"),
                p["kind"].as_str().unwrap_or("?"),
                p["level"].as_str().unwrap_or("?"),
                p["label"].as_str().unwrap_or("?")
            ));
        }
        for f in run["failures"].as_array().into_iter().flatten() {
            lines.push(format!("not proposed {}: {}", f["analyser"].as_str().unwrap_or("?"), f["reason"].as_str().unwrap_or("?")));
        }
    }
    lines.push(format!("applied {}", report["automation"]["applied"].as_array().map_or(0, Vec::len)));
    lines.join("\n") + "\n"
}

fn check(fixture_name: &str, golden: &str) {
    let store = std::env::temp_dir().join(format!("bw_cli_golden_{}_{}", golden.replace('.', "_"), std::process::id()));
    let _ = std::fs::remove_dir_all(&store);
    std::fs::create_dir_all(&store).unwrap();
    let args = ["--import", &fixture(fixture_name), "--propose", "all", "--report", "json", "--plugins-root", &store.to_string_lossy()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(args.iter().map(|s| s.to_string()), &mut out, &mut err);
    let _ = std::fs::remove_dir_all(&store);
    assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
    let report: Value = serde_json::from_slice(&out).unwrap();
    let got = projection(&report);
    let path = golden_path(golden);
    if std::env::var_os("BW_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n");
    assert_eq!(got, want, "--propose all output changed for {fixture_name}");
}

#[test]
fn propose_all_without_suggestion_matches_golden_snake() {
    check("snake_16bone.glb", "propose_all_snake_16bone.txt");
}

#[test]
fn propose_all_without_suggestion_matches_golden_quadruped() {
    check("quadruped_skeleton.glb", "propose_all_quadruped_skeleton.txt");
}
