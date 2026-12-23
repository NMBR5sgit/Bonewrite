//! `bonewrite plugin ...` end to end with a real native package: pack →
//! inspect → install → list → convert with the installed plugin → disable
//! → convert fails (no importer) → uninstall → rollback.
//!
//! Every format cdylib in the workspace shares its id with a built-in (the
//! store refuses those), so the test builds a tiny throwaway cdylib that
//! re-exports the STL importer under its own id.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ID: &str = "test.storefixture.stl";
const LIB: &str = "bw_store_fixture_plugin";

fn workspace() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fwd(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    s.strip_prefix("//?/").map(str::to_string).unwrap_or(s)
}

fn write_if_changed(p: &Path, text: &str) {
    if std::fs::read_to_string(p).ok().as_deref() != Some(text) {
        std::fs::write(p, text).unwrap();
    }
}

/// Build the fixture cdylib (its own one-crate workspace, path
/// dependencies only) and return the library path.
fn fixture_library() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let target = exe.parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf();
    let src = target.join("bw-store-fixture");
    std::fs::create_dir_all(&src).unwrap();
    let ws = workspace();
    let cargo_toml = format!(
        "[package]\nname = \"{LIB}\"\nversion = \"1.0.0\"\nedition = \"2024\"\npublish = false\n\n[lib]\ncrate-type = [\"cdylib\"]\npath = \"lib.rs\"\n\n\
         [dependencies]\nfmt_stl = {{ path = \"{}\" }}\nbw_plugin_abi = {{ path = \"{}\" }}\n\n[workspace]\n",
        fwd(&ws.join("formats/stl")),
        fwd(&ws.join("crates/plugin-abi"))
    );
    write_if_changed(&src.join("Cargo.toml"), &cargo_toml);
    write_if_changed(
        &src.join("lib.rs"),
        &format!(
            "//! STL importer re-exported under a non-built-in id (test fixture).\n\
             use bw_plugin_abi::*;\n\
             static INFO: RigPluginInfo = RigPluginInfo {{ api_version: RIG_API_VERSION, plugin_id: c\"{ID}\".as_ptr(), kinds: RIG_KIND_IMPORTER }};\n\
             extern \"C\" fn info() -> *const RigPluginInfo {{ &INFO }}\n\
             const ENTRY: PluginEntry = PluginEntry {{ info, ..fmt_stl::ENTRY }};\n\
             bw_plugin_abi::export_plugin!(ENTRY);\n"
        ),
    );
    let out_dir = target.join("bw-store-fixture-target");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--quiet", "--offline", "--lib", "--manifest-path"])
        .arg(src.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&out_dir)
        .status()
        .expect("run cargo build");
    assert!(status.success(), "building the fixture plugin failed");
    let lib = out_dir.join("debug").join(format!("{}{LIB}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
    assert!(lib.is_file(), "{} missing", lib.display());
    lib
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bw<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn show(o: &Output) -> String {
    format!("stdout:\n{}\nstderr:\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn pack_install_convert_disable_uninstall() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_cli_store_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let pkg = tmp.0.join("src/fixture");
    let bin = pkg.join("bin").join(bw_plugin_host::manifest::platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    let lib = fixture_library();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();
    std::fs::write(
        pkg.join("plugin.toml"),
        format!(
            "id = \"{ID}\"\nname = \"Store fixture STL\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [\"importer\"]\n\
             capabilities = [\"read_files\"]\nlibrary = \"{LIB}\"\n\n[importer]\nextensions = [\"stl\"]\nsniff_bytes = 256\n"
        ),
    )
    .unwrap();
    let root = tmp.0.join("plugins");
    let root_s = root.to_string_lossy().into_owned();
    let bundle = tmp.0.join("fixture.rigplugin").to_string_lossy().into_owned();
    let fixture = workspace().join("assets/fixtures/cube_ascii.stl").to_string_lossy().into_owned();
    let store = |args: &[&str]| {
        let mut v: Vec<String> = vec!["plugin".into()];
        v.extend(args.iter().map(|s| s.to_string()));
        v.extend(["--plugins-root".to_string(), root_s.clone()]);
        bw(&v)
    };
    let convert = || bw(&["--plugins-root", &root_s, "--import", &fixture, "--importer", ID, "--report", "json"]);

    // pack, twice: identical bytes.
    let o = bw(&["plugin", "pack", &pkg.to_string_lossy(), &bundle]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains(&format!("packed {ID} 1.0.0")), "{}", show(&o));
    let first = std::fs::read(&bundle).unwrap();
    assert_eq!(code(&bw(&["plugin", "pack", &pkg.to_string_lossy(), &bundle])), 0);
    assert_eq!(std::fs::read(&bundle).unwrap(), first);

    // inspect changes nothing.
    let o = store(&["inspect", &bundle]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(t.contains("backend here: native") && t.contains("read_files") && t.contains("fresh install"), "{t}");
    assert!(!root.exists());

    // install with every declared capability approved.
    let o = store(&["install", &bundle, "--approve-all"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains(&format!("installed {ID} 1.0.0 (native)")), "{}", show(&o));

    let o = store(&["list", "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let p = &v["result"]["plugins"][0];
    // Native code runs in the worker process when `bonewrite-worker` sits
    // next to the CLI (ADR-0029), else in-process.
    let worker = Path::new(env!("CARGO_BIN_EXE_bonewrite")).with_file_name(format!("bonewrite-worker{}", std::env::consts::EXE_SUFFIX)).is_file();
    let backend = if worker { "worker" } else { "native" };
    assert_eq!((p["id"].as_str(), p["loaded"].as_bool(), p["enabled"].as_bool(), p["backend"].as_str()), (Some(ID), Some(true), Some(true), Some(backend)), "{v}");
    assert_eq!(p["approved"], serde_json::json!(["read_files"]));

    // A conversion run loads the store plugin with its approvals.
    let o = convert();
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], ID);
    let o = bw(&["--plugins-root", &root_s, "--list-plugins"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains(ID), "{}", show(&o));

    // disable → the importer is gone.
    let o = store(&["disable", ID]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let o = convert();
    assert_eq!(code(&o), 3, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("no importer"), "{}", show(&o));
    assert_eq!(code(&store(&["enable", ID])), 0);
    assert_eq!(code(&convert()), 0);

    // uninstall → gone, archived; rollback reinstalls it without approvals.
    let o = store(&["uninstall", ID]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert!(!root.join(ID).exists());
    let o = convert();
    assert_eq!(code(&o), 3);
    let o = store(&["list"]);
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(t.contains("uninstalled") && t.contains("archived: 1.0.0"), "{t}");
    let o = store(&["rollback", ID]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let o = convert();
    assert_eq!(code(&o), 3, "read_files is no longer approved: {}", show(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("CAPABILITY_DENIED"), "{}", show(&o));
    assert_eq!(code(&store(&["approve", ID, "read_files"])), 0);
    assert_eq!(code(&convert()), 0);
    assert_eq!(code(&store(&["revoke", ID, "read_files"])), 0);
    assert_eq!(code(&convert()), 3);
}

#[test]
fn refusals_have_their_exit_codes() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_cli_store_refuse_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let root = tmp.0.join("plugins").to_string_lossy().into_owned();
    // A package may not take a built-in's id.
    let pkg = tmp.0.join("builtin-id");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("plugin.toml"), "id = \"bonewrite.stl\"\nname = \"Imposter\"\nversion = \"9.0.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n").unwrap();
    let o = bw(&["plugin", "install", &pkg.to_string_lossy(), "--plugins-root", &root]);
    assert_eq!(code(&o), 8, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("built-in"), "{}", show(&o));
    // Approving an undeclared capability.
    std::fs::write(pkg.join("plugin.toml"), "id = \"test.pack\"\nname = \"P\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n").unwrap();
    let o = bw(&["plugin", "install", &pkg.to_string_lossy(), "--approve", "network", "--plugins-root", &root, "--report", "json"]);
    assert_eq!(code(&o), 8, "{}", show(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("not declared"));
    // Usage errors.
    assert_eq!(code(&bw(&["plugin", "install"])), 2);
    assert_eq!(code(&bw(&["plugin"])), 2);
    let o = bw(&["plugin", "--help"]);
    assert_eq!(code(&o), 0);
    assert!(String::from_utf8_lossy(&o.stdout).contains("plugin pack"));
    // A data-only pack installs and shows in the main --list-plugins.
    let o = bw(&["plugin", "install", &pkg.to_string_lossy(), "--plugins-root", &root]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let o = bw(&["--list-plugins", "--plugins-root", &root]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("test.pack"), "{}", show(&o));
}
