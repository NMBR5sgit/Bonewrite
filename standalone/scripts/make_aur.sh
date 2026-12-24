#!/usr/bin/env bash
# Generate the AUR package bonewrite-bin (ADR-0051) for a published GitHub
# release, then build it from the real download and install-test it. Runs as
# root in a clean archlinux container (scripts/make_aur.ps1 starts it):
#   /src   read-only: this source tree
#   /out   output: PKGBUILD and .SRCINFO, ready to push to
#          ssh://aur@aur.archlinux.org/bonewrite-bin.git
# Environment: BW_VERSION (e.g. 1.1.0), BW_DEB_SHA256 (from the release's
# SHA256SUMS), BW_PACKAGER (Maintainer line).
set -euo pipefail
VERSION=${BW_VERSION:?set BW_VERSION}
DEB_SHA=${BW_DEB_SHA256:?set BW_DEB_SHA256}
PACKAGER=${BW_PACKAGER:-"Lee Weaver <98245427+NMBR5sgit@users.noreply.github.com>"}
DEB=bonewrite_${VERSION}_amd64.deb
URL="https://github.com/NMBR5sgit/Bonewrite/releases/download/v${VERSION}/${DEB}"

pacman -Syu --noconfirm --needed base-devel namcap > /tmp/pacman.log 2>&1 || { cat /tmp/pacman.log; exit 1; }
id builder > /dev/null 2>&1 || useradd -m builder
BUILD=/home/builder/aur
rm -rf "$BUILD"; install -d -o builder "$BUILD"
# The release package is named bonewrite-bin (AUR convention for prebuilt
# binaries); it provides and conflicts with a future source-built bonewrite.
sed -e "s/@VERSION@/$VERSION/g" -e "s/@DEB_SHA256@/$DEB_SHA/g" -e "s|@PACKAGER@|$PACKAGER|g" \
    -e "s|^pkgname=bonewrite$|pkgname=bonewrite-bin\nprovides=('bonewrite')\nconflicts=('bonewrite')|" \
    -e "s|^source=(\"@DEB@\")$|source=(\"$URL\")|" \
    -e "s/@DEB@/$DEB/g" \
    -e 's|/usr/share/licenses/$pkgname|/usr/share/licenses/bonewrite|' \
    /src/packaging/arch/PKGBUILD.in > "$BUILD/PKGBUILD"
grep -q "^source=(\"https://" "$BUILD/PKGBUILD" || { echo 'source URL not substituted' >&2; exit 1; }
grep -q '^pkgname=bonewrite-bin$' "$BUILD/PKGBUILD" || { echo 'pkgname not substituted' >&2; exit 1; }
chown -R builder "$BUILD"

echo "== .SRCINFO"
su builder -c "cd '$BUILD' && makepkg --printsrcinfo > .SRCINFO"
cat "$BUILD/.SRCINFO"
echo "== build from the release download"
su builder -c "cd '$BUILD' && PACKAGER='$PACKAGER' makepkg --noconfirm --cleanbuild --force --nodeps"
PKG=$(cd "$BUILD" && ls bonewrite-bin-"$VERSION"-*-x86_64.pkg.tar.zst)
namcap "$BUILD/PKGBUILD" || true
echo "== install test"
pacman -U --noconfirm "$BUILD/$PKG" > /tmp/install.log 2>&1 || { cat /tmp/install.log; exit 1; }
pacman -Q bonewrite-bin
bonewrite --version
bonewrite-mcp --version
[ -x /usr/lib/bonewrite/bonewrite-worker ] && [ -e /usr/share/licenses/bonewrite/LICENSE-MIT ]
pacman -R --noconfirm bonewrite-bin > /dev/null
[ ! -e /usr/lib/bonewrite ] || { echo 'files left after removal'; exit 1; }
cp "$BUILD/PKGBUILD" "$BUILD/.SRCINFO" /out/
echo "AUR files written to /out (PKGBUILD, .SRCINFO): PASS"
