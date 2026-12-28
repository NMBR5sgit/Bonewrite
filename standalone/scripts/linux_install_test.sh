#!/usr/bin/env bash
# Install test of the Linux packages in a clean distribution container
# (ADR-0036). Expects the packages in /pkg and the source fixtures in
# /fixtures (both read-only). Run by scripts/linux_install_test.ps1 for each
# distribution image. Checks: the .deb installs with its declared
# dependencies, the programs run, the worker sits beside the app, a rigged
# glTF converts to FBX and a project, desktop/MIME/icon files are in place,
# and removal leaves nothing behind. Then the AppImage runs without FUSE.
# Both the installed CLI and the AppImage's payload also run the release-
# candidate format matrix (scripts/rc_matrix.sh, ADR-0042); when /results is
# mounted, the matrices are copied there as <distro>-{deb,appimage}.tsv.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
# Exactly the packages of the last packaging run, as listed (and checked)
# by its SHA256SUMS.
(cd /pkg && sha256sum -c --quiet SHA256SUMS) || { echo 'SHA256SUMS check failed'; exit 1; }
DEB=/pkg/$(awk '/_amd64\.deb$/ {print $2}' /pkg/SHA256SUMS)
APPIMAGE=/pkg/$(awk '/\.AppImage$/ {print $2}' /pkg/SHA256SUMS)
[ -f "$DEB" ] && [ -f "$APPIMAGE" ] || { echo 'packages listed in SHA256SUMS not found'; exit 1; }
WORK=$(mktemp -d)
. /etc/os-release
echo "== $PRETTY_NAME"

apt-get update -qq
apt-get install -y -qq "$DEB" > "$WORK/apt.log" 2>&1 || { cat "$WORK/apt.log"; exit 1; }
echo "installed: $(dpkg-query -W -f '${Package} ${Version}' bonewrite)"

command -v bonewrite bonewrite-studio bonewrite-mcp
bonewrite --version
# The MCP server answers over stdio and exits when stdin closes.
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_formats","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}' \
    | bonewrite-mcp --plugins-root "$WORK/store" > "$WORK/mcp.json"
grep -q '"isError":false' "$WORK/mcp.json" || { cat "$WORK/mcp.json"; echo 'bonewrite-mcp did not answer'; exit 1; }
[ -x /usr/lib/bonewrite/bonewrite-worker ]
bonewrite --list-plugins --plugins-root "$WORK/store" > "$WORK/plugins.txt"
grep -q "worker process (/usr/lib/bonewrite/bonewrite-worker)" "$WORK/plugins.txt" || { cat "$WORK/plugins.txt"; echo "worker not found beside the app"; exit 1; }
bonewrite --import /fixtures/chain_3bone.glb --export "$WORK/out.fbx" --export "$WORK/out.bonewrite" --plugins-root "$WORK/store" --report json > "$WORK/convert.json"
[ -s "$WORK/out.fbx" ] && [ -s "$WORK/out.bonewrite" ]
bonewrite --import "$WORK/out.bonewrite" --propose all --plugins-root "$WORK/store" > "$WORK/propose.txt"
grep -q '^proposal ' "$WORK/propose.txt" || { cat "$WORK/propose.txt"; exit 1; }
# The Studio links and resolves its libraries (it cannot open a window here).
ldd /usr/lib/bonewrite/bonewrite-studio | grep -q 'not found' && { ldd /usr/lib/bonewrite/bonewrite-studio; exit 1; }
for f in /usr/share/applications/com.bonewrite.Studio.desktop \
         /usr/share/icons/hicolor/256x256/apps/com.bonewrite.Studio.png \
         /usr/share/icons/hicolor/16x16/apps/com.bonewrite.Studio.png \
         /usr/share/metainfo/com.bonewrite.Studio.metainfo.xml \
         /usr/share/mime/packages/com.bonewrite.Studio.xml \
         /usr/share/doc/bonewrite/copyright /usr/share/bonewrite/THIRD_PARTY.md /usr/share/bonewrite/THIRD_PARTY_NOTICES.txt \
         /usr/share/bonewrite/LICENSE-MIT /usr/share/bonewrite/LICENSE-APACHE; do
    [ -f "$f" ] || { echo "missing $f"; exit 1; }
done
TAG="${ID}-${VERSION_ID}"
save_matrix() { [ -d /results ] && cp "$1" "/results/$TAG-$2.tsv" || true; }
rc=0
bash /scripts/rc_matrix.sh /fixtures "$WORK/rc-deb" bonewrite || rc=$?
save_matrix "$WORK/rc-deb/rc_matrix.tsv" deb
[ "$rc" = 0 ] || { echo "deb: rc matrix failed ($rc)"; exit 1; }

apt-get remove -y -qq bonewrite > /dev/null
left=$(dpkg -L bonewrite 2>/dev/null || true)
[ ! -e /usr/lib/bonewrite ] && [ ! -e /usr/bin/bonewrite ] && [ ! -e /usr/bin/bonewrite-mcp ] || { echo "files left after removal: $left"; exit 1; }
# Documentation may be excluded by the image (path-exclude); it must at
# least be in the package.
dpkg-deb -c "$DEB" > "$WORK/contents.txt"
grep -q './usr/share/doc/bonewrite/THIRD_PARTY.md' "$WORK/contents.txt" || { echo 'THIRD_PARTY.md not in the package docs'; exit 1; }
echo "deb: install, run, convert, remove ok"

# AppImage: no FUSE in a container, so extract-and-run.
cp "$APPIMAGE" "$WORK/Bonewrite.AppImage"
chmod +x "$WORK/Bonewrite.AppImage"
APPIMAGE_EXTRACT_AND_RUN=1 "$WORK/Bonewrite.AppImage" cli --version
APPIMAGE_EXTRACT_AND_RUN=1 "$WORK/Bonewrite.AppImage" cli --import /fixtures/chain_3bone.glb --export "$WORK/a.glb" --plugins-root "$WORK/store" > /dev/null
[ -s "$WORK/a.glb" ]
# The matrix runs the extracted payload once (extract-and-run would unpack
# the image again for each of the ~400 invocations).
(cd "$WORK" && ./Bonewrite.AppImage --appimage-extract > /dev/null)
rc=0
bash /scripts/rc_matrix.sh /fixtures "$WORK/rc-appimage" "$WORK/squashfs-root/AppRun" cli || rc=$?
save_matrix "$WORK/rc-appimage/rc_matrix.tsv" appimage
[ "$rc" = 0 ] || { echo "AppImage: rc matrix failed ($rc)"; exit 1; }
echo "AppImage: run and convert ok"
echo "PASS $PRETTY_NAME"
