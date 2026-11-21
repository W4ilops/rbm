#!/usr/bin/env bash
# Compares the Rust `bme` with the reference C builds on fixed programs.
# Usage: run.sh ORACLE_DIR [CORE]   (ORACLE_DIR as built by ../difftest/oracle.sh;
#        run `cargo build --release --workspace` first; needs hyperfine)
# b1: dispatch loop, 30M iterations x 6 = 180,000,002 instructions.
# b3: memory read/write loop, 10M iterations x 20 = 200,000,002 instructions.
# Runs are alternated by hyperfine, 8 each, pinned to CORE (default 0) when
# taskset exists. Results depend on the machine; record CPU and profile.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
oracle=$(cd "${1:?usage: run.sh ORACLE_DIR [CORE]}" && pwd)
core=${2:-0}
rust=$here/../../target/release/bme
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
pin=(); command -v taskset >/dev/null && pin=(taskset -c "$core")
for b in b1 b3; do
    "$oracle/plain/basm" -o "$tmp/$b.bm" "$here/$b.basm"
    # Same output (none) and status from all three before timing.
    for bin in "$oracle/o2/bme" "$rust" "$oracle/plain/bme"; do "$bin" "$tmp/$b.bm"; done
    echo "### $b"
    "${pin[@]}" hyperfine -w 1 -r 8 -N \
        "$oracle/o2/bme $tmp/$b.bm" "$rust $tmp/$b.bm" "$oracle/plain/bme $tmp/$b.bm"
done
