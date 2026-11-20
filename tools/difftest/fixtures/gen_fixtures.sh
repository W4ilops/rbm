#!/usr/bin/env bash
# Regenerates fixtures from the pinned reference sources (a checkout of upstream
# at the pinned commit, given as the argument). Output goes to the test
# fixtures of the `bm` crate; the C program is compiled in a temp dir, never under upstream/.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out="$here/../../../crates/bm/tests/fixtures"
[ $# -eq 1 ] || { echo "usage: gen_fixtures.sh UPSTREAM_DIR" >&2; exit 2; }
up=$(cd "$1" && pwd)
[ "$(git -C "$up" rev-parse HEAD)" = 6384b3d7e8364370a9a3eff348cc10ad0c0b51ae ] || { echo "upstream pin mismatch" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$up"
${CC:-cc} -std=c11 -Icommon -Ibm/src -o "$tmp/dump_defs" "$here/dump_defs.c" \
    common/sv.c bm/src/types.c bm/src/bm.c -lm
"$tmp/dump_defs" > "$out/reference.txt"
"$tmp/dump_defs" dot > "$out/type_hierarchy.dot"
echo "wrote $out/reference.txt ($(wc -l < "$out/reference.txt") lines)"
