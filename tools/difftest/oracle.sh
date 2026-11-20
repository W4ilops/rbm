#!/usr/bin/env bash
# Builds the reference C implementation (a checkout of upstream at the pinned
# commit) into a directory outside it. Nothing in UPSTREAM_DIR is modified.
# Usage: oracle.sh UPSTREAM_DIR OUT_DIR
set -euo pipefail

PIN=6384b3d7e8364370a9a3eff348cc10ad0c0b51ae
case ${1:-} in ""|-h|--help) echo "usage: oracle.sh UPSTREAM_DIR OUT_DIR" >&2; exit 2 ;; esac
[ $# -eq 2 ] || { echo "usage: oracle.sh UPSTREAM_DIR OUT_DIR" >&2; exit 2; }
up=$(cd "$1" && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)

case $out/ in
    "$up"/*) echo "refusing to build inside $up" >&2; exit 1 ;;
esac

head=$(git -C "$up" rev-parse HEAD)
if [ "$head" != "$PIN" ]; then
    echo "upstream is at $head, expected $PIN" >&2
    exit 1
fi
if [ -n "$(git -C "$up" status --porcelain)" ]; then
    echo "upstream working tree is modified" >&2
    exit 1
fi

cc=${CC:-cc}
warn="-Wall -Wextra -Wswitch-enum -Wmissing-prototypes -Wconversion -Wno-missing-braces -pedantic -fno-strict-aliasing -ggdb -std=c11"
inc="-Icommon -Ibm/src -Ibasm/src"
common="common/sv.c common/arena.c common/path.c"
bm="bm/src/types.c bm/src/bm.c"
basm="basm/src/compiler.c basm/src/expr.c basm/src/fl.c basm/src/gas_arm64.c basm/src/linizer.c basm/src/nasm_sysv_x86_64.c basm/src/statement.c basm/src/target.c basm/src/tokenizer.c basm/src/verifier.c"
bang="bang/src/bang_compiler.c bang/src/bang_lexer.c bang/src/bang_parser.c bang/src/bang_diag.c"
native="bm/src/native_loader.c"

mkdir -p "$out/plain" "$out/o2" "$out/o3" "$out/san"
cd "$up"

# plain: the flags upstream's nobuild uses (no -O); reference for behavior.
p=$out/plain
$cc $warn $inc -o "$p/bme" $common $bm $native bm/src/bme.c -ldl -lm
$cc $warn $inc -o "$p/bmr" $common $bm $native bm/src/bmr.c -ldl -lm
$cc $warn $inc -o "$p/debasm" common/sv.c $bm debasm/src/debasm.c -lm
$cc $warn $inc -Ibdb/src -o "$p/bdb" common/sv.c common/arena.c $bm bdb/src/bdb.c -lm
for n in basm basm2dot expr2dot; do
    $cc $warn $inc -o "$p/$n" $common $bm $basm basm/src/$n.c -lm
done
$cc $warn $inc -Ibang/src -o "$p/bang" $common $bm $basm $bang bang/src/bang.c -lm

# o2: optimized VM binaries for performance comparisons.
$cc -std=c11 -O2 $inc -o "$out/o2/bme" $common $bm $native bm/src/bme.c -ldl -lm
$cc -std=c11 -O2 $inc -o "$out/o2/bmr" $common $bm $native bm/src/bmr.c -ldl -lm
$cc -std=c11 -O2 $inc -o "$out/o2/basm" $common $bm $basm basm/src/basm.c -lm

$cc -std=c11 -O2 $inc -Ibang/src -o "$out/o2/bang" $common $bm $basm $bang bang/src/bang.c -lm
$cc -std=c11 -O2 $inc -o "$out/o2/debasm" common/sv.c $bm debasm/src/debasm.c -lm

# o3: the same at -O3.
for n in bme bmr; do
    $cc -std=c11 -O3 $inc -o "$out/o3/$n" $common $bm $native bm/src/$n.c -ldl -lm
done
$cc -std=c11 -O3 $inc -o "$out/o3/basm" $common $bm $basm basm/src/basm.c -lm
$cc -std=c11 -O3 $inc -Ibang/src -o "$out/o3/bang" $common $bm $basm $bang bang/src/bang.c -lm
$cc -std=c11 -O3 $inc -o "$out/o3/debasm" common/sv.c $bm debasm/src/debasm.c -lm

# san: a trap on any undefined behavior marks a differential input as UB.
$cc -std=c11 -g -fsanitize=address,undefined -fno-sanitize-recover=undefined $inc \
    -o "$out/san/bme" $common $bm $native bm/src/bme.c -ldl -lm

echo "oracle built at $out (upstream $head)"
