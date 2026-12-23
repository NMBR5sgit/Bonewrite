# ADR-0042: Release-candidate test matrix

Status: ACCEPTED (2026-12-23). M10 production hardening (spec M10: "RC test matrix across platforms and formats"). No code change in the product. No new third-party component.

## Context
Before M10, the gates tested the code from the source tree (unit, integration and round-trip tests). The Linux install test checked that packages install, run, convert one file and uninstall. Nothing ran the **packaged** binaries against every fixture and every format on every supported platform. A packaging mistake could therefore ship unseen: a missing worker, a wrong RPATH, or a library absent from a minimal distro.

## Decision
- **One matrix, two twins.** `scripts/rc_matrix.ps1` (Windows) and `scripts/rc_matrix.sh` (Linux) run the same cases and write the same TSV (`case`, `expected`, `result`, `detail`). They run against a given `bonewrite` binary, never against `cargo run`.
- **Cases.** The binary converts every fixture in `assets/fixtures` (15 glTF, 17 FBX, 1 OBJ, 1 STL) to every target extension:
  - targets with an exporter (`glb`, `gltf`, `fbx`, `bonewrite`) must give exit 0 and a non-empty file, and that file must import again with exit 0;
  - import-only targets (`obj`, `stl`) must give exit 4 and "no exporter" on stderr. This checks that the refusal is explicit;
  - every file in `assets/fixtures/malformed` must be refused with exit 3.
  
  Any other outcome fails the case, including exit 7 (silent data loss), a crash or a timeout. That gives 34 × 6 + 3 = **207 cases** per platform.
- **Platforms.** On Windows, the CLI from the portable zip runs after extraction. On Linux, the `.deb` is installed, and the AppImage is extracted (`--appimage-extract`, because containers have no FUSE), each in a fresh Ubuntu 20.04, 22.04 or 24.04, or Debian 12 container (`linux_install_test.sh`, results to `/results`). That makes 9 columns.
- **Driver.** `scripts/rc_run.ps1` runs the gates (unless `-SkipGates`), packages, runs the matrices and writes `target\rc\RC_REPORT.md`, with each step's exit code and time and every case per platform. It exits with the number of failed steps. CI runs the Linux matrix in the `linux-install` job and uploads the TSVs as `rc-<distro>` artefacts.
- stderr is read raw (`System.Diagnostics.Process`), because PowerShell 5 rewrites native stderr into error records, and that would break the "no exporter" check.

## Result (1.0.0, 2026-12-23)
- Windows gate and Linux container gate: check, test (762 passed) and clippy `-D warnings` exit 0.
- `RC_REPORT.md`: verdict **PASS**, 207/207 on all 9 platform columns (1,863 cases).
- The zip, MSI (extracted with `msiexec /a`, nothing installed), MSIX and `.deb` were inspected. All contain the binaries, the licences, `THIRD_PARTY.md`, `README.md`, `PLUGIN_GUIDE.md` and `docs/{USER_GUIDE,CLI_REFERENCE,FORMAT_CAPABILITY_MATRIX}.md`, in the layout the guides' relative links expect.

## Not covered (owner or hardware)
- macOS (M9).
- The GUI on real displays and GPUs: Linux X11/Wayland, and validation on the Intel Arc A750. The matrix is CLI-only.
- Installing the MSI or MSIX on a machine, and signed packages.
- Screen-reader use (ISSUE-003).
- A hosted CI run (P0-8).
