//! The plugin author templates in sdk/templates build and pass the suite.
//! The C template is compiled with MSVC (Windows) or `cc` (elsewhere); when
//! no C compiler is found, the test says so and does not fail.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

fn check_template(pkg: &Path, samples: &Path, id: &str) {
    let r = run(&mut Registry::default(), pkg, &options(samples));
    println!("{}", r.to_text());
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(id));
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    let rt = &r.get("roundtrip:two_bones.bonelist").unwrap().details[0];
    assert!(rt.ends_with(": lossless"), "{rt}");
    assert_portable(&r, &[pkg, samples]);
}

#[test]
fn rust_template_conforms() {
    let dir = root().join("sdk/templates/rust-format-plugin");
    let lib = build_external(&dir.join("Cargo.toml"), "rust_format_plugin");
    let tmp = Tmp::new("rust_template");
    let pkg = package(&tmp.0, "bonelist", &std::fs::read_to_string(dir.join("plugin.toml")).unwrap(), Some(&lib));
    check_template(&pkg, &dir.join("samples"), "com.example.bonelist");
}

/// Compile `bonelist_plugin.c` into `out`; `Err` = no compiler (with why).
fn compile_c(src: &Path, include: &Path, out: &Path) -> Result<PathBuf, String> {
    let lib = out.join(lib_file("bonelist_c"));
    if cfg!(windows) {
        let pf86 = std::env::var("ProgramFiles(x86)").map_err(|_| "ProgramFiles(x86) is not set".to_string())?;
        let vswhere = Path::new(&pf86).join("Microsoft Visual Studio/Installer/vswhere.exe");
        let found = Command::new(&vswhere)
            .args(["-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"])
            .output()
            .map_err(|e| format!("vswhere not runnable ({}): {e}", vswhere.display()))?;
        let vs = String::from_utf8_lossy(&found.stdout).trim().to_string();
        if vs.is_empty() {
            return Err("vswhere found no Visual Studio with the x64 C++ tools".into());
        }
        let vcvars = Path::new(&vs).join("VC/Auxiliary/Build/vcvars64.bat");
        // Same invocation as scripts/check_c_header.ps1, plus /LD for a DLL.
        let script = out.join("build.cmd");
        let body = format!(
            "@echo off\r\ncall \"{}\" >nul 2>&1 || exit /b 90\r\ncl /nologo /std:c11 /W4 /WX /LD /I \"{}\" \"{}\" /Fo\"{}\\\\\" /Fe\"{}\"\r\n",
            vcvars.display(),
            include.display(),
            src.display(),
            out.display(),
            lib.display()
        );
        std::fs::write(&script, body).map_err(|e| e.to_string())?;
        let o = Command::new("cmd").arg("/c").arg(&script).output().map_err(|e| format!("cmd not runnable: {e}"))?;
        if o.status.code() == Some(90) {
            return Err(format!("vcvars64.bat failed ({})", vcvars.display()));
        }
        // The compiler exists: a failed build is a real failure.
        assert!(o.status.success(), "cl failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    } else {
        let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
        let mut cmd = Command::new(&cc);
        cmd.args(["-std=c99", "-Wall", "-Wextra", "-Werror", "-O2", "-shared", "-fPIC", "-fvisibility=hidden"]).arg("-I").arg(include).arg(src).arg("-o").arg(&lib).arg("-lm");
        if cfg!(target_os = "macos") {
            cmd.arg("-dynamiclib");
        }
        let o = cmd.output().map_err(|e| format!("'{cc}' not runnable: {e}"))?;
        assert!(o.status.success(), "{cc} failed:\n{}", String::from_utf8_lossy(&o.stderr));
    }
    Ok(lib)
}

#[test]
fn c_template_compiles_and_conforms() {
    let dir = root().join("sdk/templates/c-format-plugin");
    let tmp = Tmp::new("c_template");
    let out = tmp.0.join("build");
    std::fs::create_dir_all(&out).unwrap();
    let lib = match compile_c(&dir.join("bonelist_plugin.c"), &root().join("crates/plugin-abi/include"), &out) {
        Ok(lib) => lib,
        Err(why) => {
            println!("SKIPPED c_template_compiles_and_conforms: no C compiler: {why}");
            return;
        }
    };
    let pkg = package(&tmp.0, "bonelist-c", &std::fs::read_to_string(dir.join("plugin.toml")).unwrap(), Some(&lib));
    check_template(&pkg, &dir.join("samples"), "com.example.bonelist-c");
}
