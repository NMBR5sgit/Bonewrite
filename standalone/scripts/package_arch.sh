#!/usr/bin/env bash
# Build the Arch Linux package (ADR-0051) from the .deb of the last
# scripts/package_linux.sh run. Runs as root inside a clean archlinux
# container (scripts/package_arch.ps1 starts it):
#   /pkg   read-only: the packages and SHA256SUMS from package_linux.sh
#   /src   read-only: this source tree (for packaging/arch/PKGBUILD.in)
#   /out   output: bonewrite-<version>-1-x86_64.pkg.tar.zst, PKGBUILD,
#          SHA256SUMS.arch
# makepkg refuses to run as root, so it runs as an unprivileged user. It
# runs with --nodeps: the runtime dependencies are not needed to package
# prebuilt binaries, and arch_install_test.sh proves pacman resolves them.
set -euo pipefail
# Only the .deb is needed (CI copies just it), so only its line is checked.
(cd /pkg && grep '_amd64\.deb$' SHA256SUMS | sha256sum -c --quiet -) || { echo 'SHA256SUMS check of the .deb failed'; exit 1; }
DEB=$(awk '/_amd64\.deb$/ {print $2}' /pkg/SHA256SUMS)
DEB_SHA=$(awk '/_amd64\.deb$/ {print $1}' /pkg/SHA256SUMS)
VERSION=$(echo "$DEB" | sed -n 's/^bonewrite_\(.*\)_amd64\.deb$/\1/p')
[ -n "$VERSION" ] || { echo "error: cannot read the version from $DEB" >&2; exit 1; }
PACKAGER=${BW_PACKAGER:-"Lee Weaver <98245427+NMBR5sgit@users.noreply.github.com>"}

pacman -Syu --noconfirm --needed base-devel namcap > /tmp/pacman.log 2>&1 || { cat /tmp/pacman.log; exit 1; }
id builder > /dev/null 2>&1 || useradd -m builder
BUILD=/home/builder/build
rm -rf "$BUILD"; install -d -o builder "$BUILD"
cp "/pkg/$DEB" "$BUILD/"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@DEB@/$DEB/g" -e "s/@DEB_SHA256@/$DEB_SHA/g" -e "s|@PACKAGER@|$PACKAGER|g" \
    /src/packaging/arch/PKGBUILD.in > "$BUILD/PKGBUILD"
chown -R builder "$BUILD"

echo "== makepkg $VERSION"
su builder -c "cd '$BUILD' && PACKAGER='$PACKAGER' makepkg --noconfirm --cleanbuild --force --nodeps"
PKG=$(cd "$BUILD" && ls bonewrite-"$VERSION"-*-x86_64.pkg.tar.zst)
echo "== namcap (lint; informational)"
namcap "$BUILD/PKGBUILD" || true
namcap "$BUILD/$PKG" || true
echo "== contents"
pacman -Qip "$BUILD/$PKG" | sed -n '/^Name/,/^Install Script/p'
pacman -Qlp "$BUILD/$PKG" | grep -E '/usr/(bin|lib/bonewrite)/' 

rm -f /out/bonewrite-*-x86_64.pkg.tar.zst /out/SHA256SUMS.arch
cp "$BUILD/$PKG" "$BUILD/PKGBUILD" /out/
(cd /out && sha256sum "$PKG" > SHA256SUMS.arch && cat SHA256SUMS.arch)
echo "package written to /out/$PKG"
