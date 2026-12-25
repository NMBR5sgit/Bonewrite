# Release-candidate test matrix

How each Bonewrite release candidate is tested on every platform and package (ADR-0042).

## Run it

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\rc_run.ps1            # gates, packages, matrices
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\rc_run.ps1 -SkipGates # gates already green
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\rc_run.ps1 -SkipLinux # Windows only
```

The report is `target\rc\RC_REPORT.md`, and the raw results are `target\rc\windows\rc_matrix.tsv` and `target\rc\linux\<distro>-{deb,appimage}.tsv`. The script exits with the number of failed steps. The Linux steps need Docker. They run in throwaway containers and never touch a WSL distribution.

## What a case checks

| Input | Target | Pass when |
|---|---|---|
| every fixture (`.glb`, `.fbx`, `.obj`, `.stl`, `.ply`, `.dae`, `.3mf`) | `glb`, `gltf`, `fbx`, `obj`, `stl`, `ply`, `dae`, `3mf`, `bonewrite` | exit 0, non-empty output, and the output imports again with exit 0 (`dae` and `3mf` have exporters since ADR-0060; before that they had to give exit 4 with "no exporter") |
| every file in `assets/fixtures/malformed` | `glb` | exit 3 (refused) |

Any other result fails the case, including exit 7 (silent data loss), a crash or a timeout. There are 37 fixtures × 9 targets + 3 malformed files = 336 cases per column. BVH files are not inputs: they carry no mesh.

## Columns

| Column | Binary under test |
|---|---|
| `windows-zip` | `bonewrite.exe` from the extracted portable zip |
| `<distro>-deb` | `/usr/bin/bonewrite` after `apt install ./bonewrite_<v>_amd64.deb` |
| `<distro>-appimage` | `AppRun` (the CLI) from the extracted AppImage |

The distros are Ubuntu 20.04, 22.04 and 24.04, and Debian 12, each in a clean container.

## Results

| Release | Date | Gates (Windows / Linux) | Matrix | Verdict |
|---|---|---|---|---|
| 1.0.0 (M10) | 2026-12-23 | 762 tests passed, clippy clean / same | 207/207 on all 9 columns | PASS |

Package contents were also checked for this release: the zip, the MSI (administrative extract, no install), the MSIX and the `.deb` carry the docs and licences.

## Not covered

- macOS (M9).
- The Studio GUI on real displays and GPUs.
- Installing the MSIX, and upgrading the MSI over an older version. (The MSI was installed, used and uninstalled cleanly on Windows 11 Pro on 2026-12-23; see PROGRESS.)
- Signed packages.
- Screen readers (ISSUE-003).
- A hosted CI run.

These need the owner or hardware; see ADR-0042.
