#!/usr/bin/env bash
# Install test of the Arch package in a clean archlinux container
# (ADR-0051). Expects the package and SHA256SUMS.arch in /pkg and the source
# fixtures in /fixtures (both read-only). Checks: pacman installs it with its
# declared dependencies, the programs run, the worker sits beside the app, a
# rigged glTF converts to FBX and a project and is animated, the desktop,
# MIME, icon and licence files are in place, and removal leaves nothing.
set -euo pipefail
(cd /pkg && sha256sum -c --quiet SHA256SUMS.arch) || { echo 'SHA256SUMS.arch check failed'; exit 1; }
PKG=/pkg/$(awk '{print $2}' /pkg/SHA256SUMS.arch)
WORK=$(mktemp -d)
. /etc/os-release
echo "== $PRETTY_NAME"
pacman -Syu --noconfirm > "$WORK/sync.log" 2>&1 || { cat "$WORK/sync.log"; exit 1; }
pacman -U --noconfirm "$PKG" > "$WORK/install.log" 2>&1 || { cat "$WORK/install.log"; exit 1; }
echo "installed: $(pacman -Q bonewrite)"

command -v bonewrite bonewrite-studio bonewrite-mcp
bonewrite --version
bonewrite-mcp --version
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_formats","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}' \
    | bonewrite-mcp --plugins-root "$WORK/store" > "$WORK/mcp.json"
grep -q '"isError":false' "$WORK/mcp.json" || { cat "$WORK/mcp.json"; echo 'bonewrite-mcp did not answer'; exit 1; }
[ -x /usr/lib/bonewrite/bonewrite-worker ]
bonewrite --list-plugins --plugins-root "$WORK/store" > "$WORK/plugins.txt"
grep -q "worker process (/usr/lib/bonewrite/bonewrite-worker)" "$WORK/plugins.txt" || { cat "$WORK/plugins.txt"; echo "worker not found beside the app"; exit 1; }
bonewrite --import /fixtures/chain_3bone.glb --export "$WORK/out.fbx" --export "$WORK/out.bonewrite" --plugins-root "$WORK/store" --report json > "$WORK/convert.json"
[ -s "$WORK/out.fbx" ] && [ -s "$WORK/out.bonewrite" ]
bonewrite --import /fixtures/chain_3bone.glb --animate twist --export "$WORK/anim.glb" --plugins-root "$WORK/store" --report json > "$WORK/animate.json"
grep -q '"animation"' "$WORK/animate.json" && [ -s "$WORK/anim.glb" ] || { cat "$WORK/animate.json"; echo 'animate failed'; exit 1; }

APP_ID=com.bonewrite.Studio
for f in /usr/share/applications/$APP_ID.desktop /usr/share/metainfo/$APP_ID.metainfo.xml \
         /usr/share/mime/packages/$APP_ID.xml /usr/share/icons/hicolor/256x256/apps/$APP_ID.png \
         /usr/share/licenses/bonewrite/LICENSE-MIT /usr/share/licenses/bonewrite/LICENSE-APACHE \
         /usr/share/licenses/bonewrite/THIRD_PARTY.md /usr/share/licenses/bonewrite/THIRD_PARTY_NOTICES.txt; do
    [ -e "$f" ] || { echo "missing: $f"; exit 1; }
done
grep -q '^Exec=bonewrite-studio' /usr/share/applications/$APP_ID.desktop

pacman -R --noconfirm bonewrite > "$WORK/remove.log" 2>&1 || { cat "$WORK/remove.log"; exit 1; }
! command -v bonewrite > /dev/null
[ ! -e /usr/lib/bonewrite ] && [ ! -e /usr/share/bonewrite ] && [ ! -e /usr/share/licenses/bonewrite ] || { echo 'files left after removal'; exit 1; }
echo "arch install test: PASS"
