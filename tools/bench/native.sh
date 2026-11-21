#!/usr/bin/env bash
# Compares native programs, unchecked and checked (`-checked`), with the
# virtual machine on fixed programs. Needs nasm, ld and hyperfine; build the
# workspace in release mode first.
# Usage: native.sh [CORE]   (default 0, used with taskset when it exists)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=$here/../../target/release
core=${1:-0}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
pin=(); command -v taskset >/dev/null && pin=(taskset -c "$core")
for b in b1 b3 fib; do
    "$bin/basm" -o "$tmp/$b.bm" "$here/$b.basm"
    for mode in plain checked; do
        flag=(); [ "$mode" = checked ] && flag=(-checked)
        "$bin/basm" -t nasm-linux-x86-64 "${flag[@]}" -o "$tmp/$b-$mode.asm" "$here/$b.basm"
        nasm -f elf64 "$tmp/$b-$mode.asm" -o "$tmp/$b-$mode.o"
        ld "$tmp/$b-$mode.o" -o "$tmp/$b-$mode"
    done
    # The same output and status from all three before timing.
    "$bin/bme" "$tmp/$b.bm" > "$tmp/$b.vm"
    "$tmp/$b-plain" > "$tmp/$b.plain"
    "$tmp/$b-checked" > "$tmp/$b.checked"
    cmp "$tmp/$b.vm" "$tmp/$b.plain"
    cmp "$tmp/$b.vm" "$tmp/$b.checked"
    echo "### $b"
    "${pin[@]}" hyperfine -w 1 -r 8 -N \
        "$bin/bme $tmp/$b.bm" "$tmp/$b-plain" "$tmp/$b-checked"
done
