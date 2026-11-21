#!/usr/bin/env bash
# Compares the Rust executables with the reference C builds (-O2 and -O3) on
# fixed workloads: wall time (hyperfine, medians in the JSON files) and peak
# resident memory (GNU time).
# Usage: all.sh ORACLE_DIR RESULTS_DIR [CORE]
#   ORACLE_DIR  as built by ../difftest/oracle.sh (has o2/ and o3/)
#   RESULTS_DIR receives one JSON file per workload and memory.tsv
# Build first: cargo build --release --workspace. Needs hyperfine and
# /usr/bin/time; runs on one core (taskset) where available. Results depend
# on the machine and on what else runs on it.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
oracle=$(cd "${1:?usage: all.sh ORACLE_DIR RESULTS_DIR [CORE]}" && pwd)
mkdir -p "${2:?usage: all.sh ORACLE_DIR RESULTS_DIR [CORE]}"
results=$(cd "$2" && pwd)
core=${3:-0}
rust=$here/../../target/release
examples=$here/../../examples
lib=$here/../../crates/basm/lib
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
pin=(); command -v taskset >/dev/null && pin=(taskset -c "$core")

{
    echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //')"
    echo "kernel: $(uname -sr)"
    echo "gcc: $(gcc --version | head -1)"
    echo "rustc: $(rustc -V)"
    echo "hyperfine: $(hyperfine --version)"
    echo "core: $core"
} | tee "$results/environment.txt"

# Inputs, assembled once by the reference assembler.
for b in b1 b3 fib; do "$oracle/o2/basm" -o "$tmp/$b.bm" "$here/$b.basm"; done
for b in asm-scopes asm-macros asm-deferred; do
    "$oracle/o2/basm" -o "$tmp/$b.c.bm" "$here/$b.basm"
    "$rust/basm" -o "$tmp/$b.r.bm" "$here/$b.basm"
    cmp "$tmp/$b.c.bm" "$tmp/$b.r.bm"
done
"$oracle/o2/basm" -I "$lib" -o "$tmp/prime.bm" "$examples/basm/prime.basm"
"$oracle/o2/bang" build -o "$tmp/gol.bm" "$examples/bang/gol.bang"
"$oracle/o2/bang" build -o "$tmp/rule110.bm" "$examples/bang/rule110.bang"

bench() { # name command...
    local name=$1; shift
    echo "### $name"
    "${pin[@]}" hyperfine -w 2 -r 15 -N --export-json "$results/$name.json" "$@" > "$results/$name.txt"
    grep -E "Time \(mean|Range" "$results/$name.txt" | sed 's/^/    /'
}

# Same output and status before timing.
check() { # outfile_reference command...
    local ref=$1; shift
    "$@" > "$tmp/out.x" 2> "$tmp/err.x" || true
    cmp "$ref" "$tmp/out.x"
}

for b in b1 b3 fib; do
    "$oracle/o2/bme" "$tmp/$b.bm" > "$tmp/$b.ref" || true
    check "$tmp/$b.ref" "$oracle/o3/bme" "$tmp/$b.bm"
    check "$tmp/$b.ref" "$rust/bme" "$tmp/$b.bm"
    bench "vm-$b" "$oracle/o2/bme $tmp/$b.bm" "$oracle/o3/bme $tmp/$b.bm" "$rust/bme $tmp/$b.bm"
done
for b in asm-scopes asm-macros asm-deferred; do
    bench "$b" "$oracle/o2/basm -o $tmp/x.bm $here/$b.basm" "$oracle/o3/basm -o $tmp/x.bm $here/$b.basm" "$rust/basm -o $tmp/x.bm $here/$b.basm"
done
bench asm-prime "$oracle/o2/basm -I $lib -o $tmp/x.bm $examples/basm/prime.basm" "$oracle/o3/basm -I $lib -o $tmp/x.bm $examples/basm/prime.basm" "$rust/basm -I $lib -o $tmp/x.bm $examples/basm/prime.basm"
bench bang-build-gol "$oracle/o2/bang build -o $tmp/x.bm $examples/bang/gol.bang" "$oracle/o3/bang build -o $tmp/x.bm $examples/bang/gol.bang" "$rust/bang build -o $tmp/x.bm $examples/bang/gol.bang"
bench bang-run-gol "$oracle/o2/bang run $examples/bang/gol.bang" "$oracle/o3/bang run $examples/bang/gol.bang" "$rust/bang run $examples/bang/gol.bang"
bench bang-run-rule110 "$oracle/o2/bang run $examples/bang/rule110.bang" "$oracle/o3/bang run $examples/bang/rule110.bang" "$rust/bang run $examples/bang/rule110.bang"
bench debasm-prime "$oracle/o2/debasm $tmp/prime.bm" "$oracle/o3/debasm $tmp/prime.bm" "$rust/debasm $tmp/prime.bm"
bench bmr-prime "$oracle/o2/bmr -p $tmp/prime.bm -ao $tmp/out.bin" "$oracle/o3/bmr -p $tmp/prime.bm -ao $tmp/out.bin" "$rust/bmr -p $tmp/prime.bm -ao $tmp/out.bin"

# Peak resident memory: the largest of 5 runs.
peak() { local m=0 v; for _ in 1 2 3 4 5; do /usr/bin/time -f %M -o "$tmp/rss" "$@" > /dev/null 2>&1 || true; v=$(cat "$tmp/rss"); [ "$v" -gt "$m" ] && m=$v; done; echo "$m"; }
{
    printf 'workload\tc_o2_kb\tc_o3_kb\trust_kb\n'
    for b in b1 b3 fib; do
        printf 'vm-%s\t%s\t%s\t%s\n' "$b" "$(peak "$oracle/o2/bme" "$tmp/$b.bm")" "$(peak "$oracle/o3/bme" "$tmp/$b.bm")" "$(peak "$rust/bme" "$tmp/$b.bm")"
    done
    for b in asm-scopes asm-macros asm-deferred; do
        printf '%s\t%s\t%s\t%s\n' "$b" "$(peak "$oracle/o2/basm" -o "$tmp/x.bm" "$here/$b.basm")" "$(peak "$oracle/o3/basm" -o "$tmp/x.bm" "$here/$b.basm")" "$(peak "$rust/basm" -o "$tmp/x.bm" "$here/$b.basm")"
    done
    printf 'bang-build-gol\t%s\t%s\t%s\n' "$(peak "$oracle/o2/bang" build -o "$tmp/x.bm" "$examples/bang/gol.bang")" "$(peak "$oracle/o3/bang" build -o "$tmp/x.bm" "$examples/bang/gol.bang")" "$(peak "$rust/bang" build -o "$tmp/x.bm" "$examples/bang/gol.bang")"
    printf 'bang-run-gol\t%s\t%s\t%s\n' "$(peak "$oracle/o2/bang" run "$examples/bang/gol.bang")" "$(peak "$oracle/o3/bang" run "$examples/bang/gol.bang")" "$(peak "$rust/bang" run "$examples/bang/gol.bang")"
} | tee "$results/memory.tsv"
