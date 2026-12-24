# ADR-0051: Arch Linux package

Status: ACCEPTED (2026-12-23). The owner asked for a package for Arch Linux. No new crates.

## Context

- The Linux packages are a `.deb` and an AppImage (ADR-0036). Both are built in an Ubuntu 20.04 container (glibc 2.31), so they run on any newer glibc.
- Arch Linux installs packages with pacman, which needs a `.pkg.tar.zst` built by `makepkg` from a PKGBUILD. The `.deb` does not fit pacman, and the AppImage does not give menu entries, file types or clean removal through the package manager.

## Decision

- **Same binaries.** `packaging/arch/PKGBUILD.in` is a template. `scripts/package_arch.sh` fills in the version, the `.deb` name and its SHA-256 from the `SHA256SUMS` of the last `package_linux.sh` run. The PKGBUILD's `package()` unpacks the `.deb`'s `data.tar.*` with `bsdtar`. So the Arch package holds the exact files the Debian and Ubuntu install tests have checked: `/usr/lib/bonewrite`, the `/usr/bin` links, the desktop entry, AppStream metainfo, MIME type and hicolor icons.
- **Arch conventions:**
  - The licences are linked from `/usr/share/licenses/bonewrite`, and the Debian `copyright` file is removed.
  - `license=('MIT OR Apache-2.0')` (SPDX).
  - `options=('!strip' '!debug')`: the binaries are already stripped.
  - The pacman hooks of `shared-mime-info`, `desktop-file-utils` and `gtk-update-icon-cache` refresh the caches, so the package needs no install script.
- **Dependencies:**
  - `glibc` and `libgcc` are linked.
  - `libxkbcommon`, `libglvnd` (OpenGL/EGL fallback) and `vulkan-icd-loader` are loaded at run time by winit and wgpu, so namcap reports them as "may not be needed". This is expected. The `.deb` lists the same libraries by hand for the same reason.
  - `hicolor-icon-theme` owns the icon folders.
  - Optional dependencies: `vulkan-driver` and the X11 and Wayland client libraries.
- **Build:**
  - `makepkg` runs as an unprivileged user in a clean `archlinux:latest` container (`scripts/package_arch.ps1` locally; job `arch` in CI).
  - It runs with `--nodeps`: runtime dependencies are not needed to package prebuilt files.
  - namcap runs on the PKGBUILD and on the package. Its output is informational.
- **Install test:** `scripts/arch_install_test.sh` runs in another clean `archlinux:latest` container and checks:
  - the checksum, then `pacman -U` resolving the dependencies;
  - the three programs and the worker beside the app, and an MCP answer;
  - glTF → FBX and project conversion, and an animation bake;
  - the desktop, MetaInfo, MIME, icon and licence files;
  - that `pacman -R` leaves nothing in `/usr/lib/bonewrite`, `/usr/share/bonewrite` or `/usr/share/licenses/bonewrite`.

## Consequences

- An Arch build is exactly as current as the `.deb` it was made from, and needs no Rust toolchain on Arch.
- `archlinux:latest` is a rolling image. A dependency rename in Arch (as with `gcc-libs` → `libgcc`) shows up as a CI failure in the `arch` job, not on a user's machine.
- **AUR (owner decision, 2026-12-24):** the package is published as `bonewrite-bin`. `scripts/make_aur.ps1` reads the `.deb` checksum from the GitHub release's `SHA256SUMS` and fills in the same template with the release download URL, plus `provides`/`conflicts` of `bonewrite`. It writes `packaging/aur/bonewrite-bin/{PKGBUILD,.SRCINFO}`, and it builds, installs and removes the package from the real download in a clean container. Those two files are pushed to `ssh://aur@aur.archlinux.org/bonewrite-bin.git`. For each release: publish the GitHub release, run `make_aur.ps1`, then commit and push to the AUR.
