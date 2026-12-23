#!/usr/bin/env bash
# Release-candidate format matrix (ADR-0042), run against an installed or
# packaged `bonewrite` CLI. Twin of scripts/rc_matrix.ps1; keep the two in step.
#
# Usage: rc_matrix.sh <fixtures dir> <work dir> <bonewrite command...>
#   e.g. rc_matrix.sh /fixtures /tmp/rc bonewrite
#        rc_matrix.sh /fixtures /tmp/rc env APPIMAGE_EXTRACT_AND_RUN=1 ./Bonewrite.AppImage cli
#
# For every mesh fixture (glb, fbx, obj, stl, ply, dae, 3mf) and every target extension:
#   - targets with an exporter (glb, gltf, fbx, obj, stl, ply, bonewrite):
#     exit 0, a non-empty output, and the output imports again with exit 0;
#   - import-only targets (dae, 3mf): exit 4 and "no exporter" on stderr;
# and every file in <fixtures>/malformed must be refused with exit 3.
# Any other outcome (including 7 = silent data loss, or a crash) fails.
# Writes <work dir>/rc_matrix.tsv and prints a summary; exits with the
# number of failed cases (capped at 100).
set -u
[ $# -ge 3 ] || { echo "usage: $0 <fixtures> <work> <bonewrite command...>" >&2; exit 2; }
FIX=$1
WORK=$2
shift 2
BW=("$@")

EXPORT_EXTS="glb gltf fbx obj stl ply bonewrite"
IMPORT_ONLY_EXTS="dae 3mf"

mkdir -p "$WORK/out" "$WORK/store"
TSV=$WORK/rc_matrix.tsv
printf 'input\ttarget\texpected\texit\treimport\tresult\n' > "$TSV"
pass=0
fail=0

record() { # input target expected exit reimport ok
    local result=PASS
    if [ "$6" = 1 ]; then pass=$((pass + 1)); else result=FAIL; fail=$((fail + 1)); fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "$result" >> "$TSV"
    [ "$result" = PASS ] || echo "FAIL $1 -> $2: expected $3, exit $4, reimport $5" >&2
}

run_bw() { # args... ; sets code, leaves stderr in $WORK/err.txt
    "${BW[@]}" "$@" --plugins-root "$WORK/store" > "$WORK/stdout.txt" 2> "$WORK/err.txt"
    code=$?
}

for f in "$FIX"/*.glb "$FIX"/*.fbx "$FIX"/*.obj "$FIX"/*.stl "$FIX"/*.ply "$FIX"/*.dae "$FIX"/*.3mf; do
    [ -f "$f" ] || continue
    name=$(basename "$f")
    stem=${name%.*}
    src_ext=${name##*.}
    for ext in $EXPORT_EXTS; do
        out=$WORK/out/$stem.from-$src_ext.$ext
        rm -f "$out"
        run_bw --import "$f" --export "$out"
        export_code=$code
        re=-
        ok=0
        if [ "$export_code" = 0 ] && [ -s "$out" ]; then
            run_bw --import "$out"
            re=$code
            [ "$re" = 0 ] && ok=1
        fi
        record "$name" "$ext" "exit 0, reimport 0" "$export_code" "$re" "$ok"
    done
    for ext in $IMPORT_ONLY_EXTS; do
        run_bw --import "$f" --export "$WORK/out/$stem.from-$src_ext.$ext"
        ok=0
        if [ "$code" = 4 ] && grep -q 'no exporter' "$WORK/err.txt"; then ok=1; fi
        record "$name" "$ext" "exit 4 (import-only)" "$code" "-" "$ok"
    done
done

for f in "$FIX"/malformed/*; do
    case "$f" in *.txt|*.md) continue ;; esac
    [ -f "$f" ] || continue
    run_bw --import "$f" --export "$WORK/out/malformed.glb"
    ok=0
    [ "$code" = 3 ] && ok=1
    record "malformed/$(basename "$f")" "glb" "exit 3 (refused)" "$code" "-" "$ok"
done

echo "rc matrix: $pass passed, $fail failed ($TSV)"
[ "$fail" -gt 100 ] && fail=100
exit "$fail"
