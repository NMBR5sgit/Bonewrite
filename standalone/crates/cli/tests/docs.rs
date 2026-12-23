//! Keeps `docs/CLI_REFERENCE.md` honest: it must document every flag the
//! binary's help text lists, mention no flag the binary does not have, and
//! name every exit-code constant with its number.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn reference() -> String {
    let p = root().join("docs/CLI_REFERENCE.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// stdout of `bonewrite <args>`, which must succeed.
fn help(args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite");
    assert_eq!(o.status.code(), Some(0), "bonewrite {args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Every `--long-flag` in `text`.
fn long_flags(text: &str) -> BTreeSet<String> {
    let b = text.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i + 2 < b.len() {
        let starts_word = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'-');
        if starts_word && b[i] == b'-' && b[i + 1] == b'-' && b[i + 2].is_ascii_lowercase() {
            let mut j = i + 2;
            while j < b.len() && (b[j].is_ascii_lowercase() || b[j] == b'-') {
                j += 1;
            }
            out.insert(text[i..j].trim_end_matches('-').to_string());
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Short flags listed in a help text as `-h, --help`.
fn short_flags(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim_start();
            let b = t.as_bytes();
            (b.len() > 2 && b[0] == b'-' && b[1].is_ascii_alphabetic() && b[2] == b',').then(|| t[..2].to_string())
        })
        .collect()
}

fn all_help() -> String {
    format!("{}\n{}", help(&["--help"]), help(&["plugin", "--help"]))
}

#[test]
fn every_help_flag_is_documented() {
    let doc = reference();
    let help = all_help();
    let missing: Vec<String> = long_flags(&help).into_iter().chain(short_flags(&help)).filter(|f| !doc.contains(&format!("`{f}`"))).collect();
    assert!(missing.is_empty(), "docs/CLI_REFERENCE.md does not document (as `flag` in backticks): {missing:?}");
}

#[test]
fn every_documented_flag_exists() {
    let doc = reference();
    let known = long_flags(&all_help());
    let unknown: Vec<String> = long_flags(&doc).into_iter().filter(|f| !known.contains(f)).collect();
    assert!(unknown.is_empty(), "docs/CLI_REFERENCE.md mentions flags that --help does not list: {unknown:?}");
}

#[test]
fn every_subcommand_is_documented() {
    let doc = reference();
    let usage = help(&["plugin", "--help"]);
    for line in usage.lines().filter(|l| l.trim_start().starts_with("bonewrite plugin ")) {
        let cmd = line.split_whitespace().nth(2).expect("a plugin command");
        assert!(doc.contains(&format!("bonewrite plugin {cmd}")), "plugin command {cmd} is not in the synopsis of CLI_REFERENCE.md");
        let cell = format!("`{cmd}`");
        let first_column = |l: &str| l.starts_with('|') && l.split('|').nth(1).is_some_and(|c| c.contains(&cell));
        assert!(doc.lines().any(first_column), "plugin command {cmd} has no row in the command table");
    }
}

/// `pub const EXIT_X: i32 = N;` lines of the CLI library.
fn exit_constants() -> Vec<(String, i32)> {
    let src = std::fs::read_to_string(root().join("crates/cli/src/lib.rs")).expect("read crates/cli/src/lib.rs");
    let v: Vec<(String, i32)> = src
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("pub const EXIT_")?;
            let (name, value) = rest.split_once(": i32 =")?;
            Some((format!("EXIT_{name}"), value.trim().trim_end_matches(';').trim().parse().ok()?))
        })
        .collect();
    assert!(v.len() >= 10, "found only {} exit constants; did the declaration style change?", v.len());
    v
}

#[test]
fn every_exit_code_is_documented() {
    let doc = reference();
    for (name, n) in exit_constants() {
        let row = doc.lines().find(|l| l.starts_with('|') && l.contains(&format!("`{name}`")));
        let Some(row) = row else { panic!("{name} has no row in the exit code table of CLI_REFERENCE.md") };
        assert!(row.contains(&format!("| `{n}` |")), "the row for {name} must give code {n}: {row}");
    }
}

#[test]
fn documented_exit_codes_are_real() {
    let known: BTreeSet<String> = exit_constants().into_iter().map(|(name, _)| name).collect();
    let doc = reference();
    for line in doc.lines().filter(|l| l.starts_with("| `") && l.contains("`EXIT_")) {
        let name = line.split('`').find(|s| s.starts_with("EXIT_")).expect("a constant name");
        assert!(known.contains(name), "CLI_REFERENCE.md documents {name}, which does not exist");
    }
}

#[test]
fn help_lists_every_exit_code() {
    // The help text and the reference must agree on the set of codes.
    let text = help(&["--help"]);
    let tail = text.split("EXIT CODES:").nth(1).expect("an EXIT CODES section");
    for (name, n) in exit_constants() {
        if n == 0 {
            continue;
        }
        assert!(tail.split(|c: char| !c.is_ascii_digit()).any(|w| w == n.to_string()), "--help does not mention exit code {n} ({name})");
    }
}
