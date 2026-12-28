#!/usr/bin/env bash
# Build the Linux release packages (spec M8: AppImage and .deb; ADR-0036).
# Runs inside the build container (packaging/linux/Dockerfile, glibc 2.31):
#   powershell -File scripts\linux_docker.ps1 -Command 'bash scripts/package_linux.sh'
# Outputs to $BW_OUT (default target/packages):
#   bonewrite_<version>_amd64.deb, Bonewrite-<version>-x86_64.AppImage, SHA256SUMS
#
# Environment:
#   CARGO_TARGET_DIR   cargo output (the container uses a volume)
#   BW_OUT             output folder
#   BW_MAINTAINER      Debian Maintainer field (set it before publishing)
#   SOURCE_DATE_EPOCH  fixed timestamp for reproducible archives (default:
#                      the newest source file's mtime is NOT used; default is
#                      the current time)
set -euo pipefail
cd "$(dirname "$0")/.."
SRC=$PWD
OUT=${BW_OUT:-$SRC/target/packages}
TARGET=${CARGO_TARGET_DIR:-$SRC/target}
APP_ID=com.bonewrite.Studio
MAINTAINER=${BW_MAINTAINER:-"Lee Weaver <98245427+NMBR5sgit@users.noreply.github.com>"}
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(date +%s)}
DATE=$(date -u -d "@$SOURCE_DATE_EPOCH" +%Y-%m-%d)
[ -n "$VERSION" ] || { echo "error: no workspace version in Cargo.toml" >&2; exit 1; }
mkdir -p "$OUT"
# Only this run's packages may be in the output folder (older versions
# would be picked up by the install test and by uploads).
rm -f "$OUT"/bonewrite_*_amd64.deb "$OUT"/Bonewrite-*-x86_64.AppImage "$OUT/SHA256SUMS"

# Pinned tools (downloaded once into the target volume, checked by sha256).
TOOLS=$TARGET/tools
APPIMAGETOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
APPIMAGETOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
fetch() { # url sha file
    if [ ! -f "$3" ] || ! echo "$2  $3" | sha256sum -c --status; then
        mkdir -p "$(dirname "$3")"
        curl -sSfL -o "$3.part" "$1"
        echo "$2  $3.part" | sha256sum -c --status || { echo "error: checksum mismatch for $1" >&2; rm -f "$3.part"; exit 1; }
        mv "$3.part" "$3"
    fi
    chmod +x "$3"
}

echo "== build (release) $VERSION"
cargo build --release --locked -p bw_app_ui -p bw_cli -p bw_worker -p bw_mcp
BIN=$TARGET/release
for b in bonewrite bonewrite-studio bonewrite-worker bonewrite-mcp; do
    [ -x "$BIN/$b" ] || { echo "error: $BIN/$b missing" >&2; exit 1; }
done

subst() { sed -e "s/@APP_ID@/$APP_ID/g" -e "s/@VERSION@/$VERSION/g" -e "s/@DATE@/$DATE/g" "$1" > "$2"; }

echo "== stage"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
ROOT=$WORK/root
install -d "$ROOT/usr/lib/bonewrite" "$ROOT/usr/bin" "$ROOT/usr/share/applications" \
    "$ROOT/usr/share/metainfo" \
    "$ROOT/usr/share/mime/packages" "$ROOT/usr/share/doc/bonewrite" "$ROOT/usr/share/bonewrite"
# The three programs sit together so the plugin worker is found next to
# the app (current_exe resolves the /usr/bin symlinks).
for b in bonewrite bonewrite-studio bonewrite-worker bonewrite-mcp; do
    install -m 0755 "$BIN/$b" "$ROOT/usr/lib/bonewrite/$b"
    strip --strip-unneeded "$ROOT/usr/lib/bonewrite/$b"
done
ln -s ../lib/bonewrite/bonewrite "$ROOT/usr/bin/bonewrite"
ln -s ../lib/bonewrite/bonewrite-studio "$ROOT/usr/bin/bonewrite-studio"
ln -s ../lib/bonewrite/bonewrite-mcp "$ROOT/usr/bin/bonewrite-mcp"
subst packaging/linux/bonewrite-studio.desktop "$ROOT/usr/share/applications/$APP_ID.desktop"
subst packaging/linux/bonewrite.metainfo.xml "$ROOT/usr/share/metainfo/$APP_ID.metainfo.xml"
subst packaging/linux/bonewrite-mime.xml "$ROOT/usr/share/mime/packages/$APP_ID.xml"
# Icon sizes generated from assets/branding/bonewrite_icon.png (scripts/make_icons.ps1).
for n in 16 24 32 48 64 128 256 512; do
    install -D -m 0644 "assets/branding/icons/bonewrite-$n.png" "$ROOT/usr/share/icons/hicolor/${n}x${n}/apps/$APP_ID.png"
done
for f in THIRD_PARTY.md THIRD_PARTY_NOTICES.txt LICENSE-MIT LICENSE-APACHE PLUGIN_GUIDE.md README.md; do
    install -m 0644 "$f" "$ROOT/usr/share/doc/bonewrite/$f"
done
# User docs keep the docs/ layout (their links are relative, ADR-0042).
for f in docs/GETTING_STARTED.md docs/USER_GUIDE.md docs/CLI_REFERENCE.md docs/FORMAT_CAPABILITY_MATRIX.md docs/MCP.md; do
    install -D -m 0644 "$f" "$ROOT/usr/share/doc/bonewrite/$f"
done
# Licence texts and third-party notices also live outside /usr/share/doc,
# which minimal images (Docker, cloud) exclude from installation; only the
# copyright file is always kept, and it points here.
for f in THIRD_PARTY.md THIRD_PARTY_NOTICES.txt LICENSE-MIT LICENSE-APACHE; do
    install -m 0644 "$f" "$ROOT/usr/share/bonewrite/$f"
done
cat > "$ROOT/usr/share/doc/bonewrite/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Bonewrite
Comment: Third-party components and their licences: /usr/share/bonewrite/THIRD_PARTY.md;
 the notices their licences require (rar-reader, BSD-2-Clause, with the libarchive
 copyrights): /usr/share/bonewrite/THIRD_PARTY_NOTICES.txt

Files: *
Copyright: 2026 The Bonewrite authors
License: MIT or Apache-2.0
 The full texts are in /usr/share/bonewrite/LICENSE-MIT and
 /usr/share/bonewrite/LICENSE-APACHE (also /usr/share/common-licenses/Apache-2.0).
EOF
find "$ROOT" -type d -exec chmod 0755 {} +

echo "== validate desktop integration"
desktop-file-validate "$ROOT/usr/share/applications/$APP_ID.desktop"
appstreamcli validate --no-net "$ROOT/usr/share/metainfo/$APP_ID.metainfo.xml"
"$ROOT/usr/lib/bonewrite/bonewrite" --version

echo "== .deb"
DEB=$WORK/deb
cp -a "$ROOT" "$DEB"
mkdir -p "$WORK/shlibs/debian"
echo "Source: bonewrite" > "$WORK/shlibs/debian/control"
SHLIBS=$(cd "$WORK/shlibs" && dpkg-shlibdeps -O -e"$ROOT/usr/lib/bonewrite/bonewrite" -e"$ROOT/usr/lib/bonewrite/bonewrite-studio" -e"$ROOT/usr/lib/bonewrite/bonewrite-worker" -e"$ROOT/usr/lib/bonewrite/bonewrite-mcp" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
[ -n "$SHLIBS" ] || { echo "error: dpkg-shlibdeps found no dependencies" >&2; exit 1; }
SIZE=$(du -sk "$DEB/usr" | cut -f1)
install -d "$DEB/DEBIAN"
# winit and wgpu load the windowing and graphics libraries at run time
# (dlopen), so dpkg-shlibdeps cannot see them; they are listed by hand.
cat > "$DEB/DEBIAN/control" <<EOF
Package: bonewrite
Version: $VERSION
Architecture: amd64
Maintainer: $MAINTAINER
Installed-Size: $SIZE
Depends: $SHLIBS, libxkbcommon0, libvulkan1 | libgl1
Recommends: libx11-6, libxcursor1, libxi6, libxrandr2, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libwayland-egl1, mesa-vulkan-drivers
Section: graphics
Priority: optional
Homepage: https://bonewrite.com/
Description: standalone 3D rigging studio
 Bonewrite builds skeletons for any topology, binds and paints skin
 weights, and converts rigs between glTF, FBX, COLLADA, BVH, OBJ, STL, PLY
 and 3MF with a report of everything a format cannot carry. Includes the
 Studio (bonewrite-studio), the headless command line (bonewrite), an MCP
 server for AI agents (bonewrite-mcp) and the plugin worker process.
EOF
DEBFILE=$OUT/bonewrite_${VERSION}_amd64.deb
dpkg-deb --root-owner-group -Zxz --build "$DEB" "$DEBFILE" > /dev/null
dpkg-deb --info "$DEBFILE" | sed -n '/Package:/,$p'

echo "== AppImage"
fetch "$APPIMAGETOOL_URL" "$APPIMAGETOOL_SHA" "$TOOLS/appimagetool-1.9.1-x86_64.AppImage"
fetch "$RUNTIME_URL" "$RUNTIME_SHA" "$TOOLS/runtime-20251108-x86_64"
APPDIR=$WORK/Bonewrite.AppDir
cp -a "$ROOT" "$APPDIR"
rm -f "$APPDIR/usr/bin/bonewrite" "$APPDIR/usr/bin/bonewrite-studio" "$APPDIR/usr/bin/bonewrite-mcp"
ln -s ../lib/bonewrite/bonewrite "$APPDIR/usr/bin/bonewrite"
ln -s ../lib/bonewrite/bonewrite-studio "$APPDIR/usr/bin/bonewrite-studio"
ln -s ../lib/bonewrite/bonewrite-mcp "$APPDIR/usr/bin/bonewrite-mcp"
cp "$APPDIR/usr/share/applications/$APP_ID.desktop" "$APPDIR/$APP_ID.desktop"
cp "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png" "$APPDIR/$APP_ID.png"
ln -s "$APP_ID.png" "$APPDIR/.DirIcon"
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# Bonewrite AppImage entry point. `Bonewrite.AppImage` opens the Studio;
# `Bonewrite.AppImage cli <args>` runs the headless command line;
# `Bonewrite.AppImage mcp <args>` runs the MCP server (docs/MCP.md).
HERE=$(dirname "$(readlink -f "$0")")
if [ "${1:-}" = "cli" ]; then
    shift
    exec "$HERE/usr/lib/bonewrite/bonewrite" "$@"
fi
if [ "${1:-}" = "mcp" ]; then
    shift
    exec "$HERE/usr/lib/bonewrite/bonewrite-mcp" "$@"
fi
exec "$HERE/usr/lib/bonewrite/bonewrite-studio" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"
APPIMAGE=$OUT/Bonewrite-${VERSION}-x86_64.AppImage
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TOOLS/appimagetool-1.9.1-x86_64.AppImage" \
    --runtime-file "$TOOLS/runtime-20251108-x86_64" "$APPDIR" "$APPIMAGE" > "$WORK/appimagetool.log" 2>&1 \
    || { cat "$WORK/appimagetool.log" >&2; exit 1; }
chmod 0755 "$APPIMAGE"
APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGE" cli --version
APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGE" mcp --version

echo "== checksums"
(cd "$OUT" && sha256sum "$(basename "$DEBFILE")" "$(basename "$APPIMAGE")" > SHA256SUMS && cat SHA256SUMS)
echo "packages written to $OUT"
