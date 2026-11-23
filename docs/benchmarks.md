# Benchmarks

Timings of the Rust executables against the C originals on a few fixed
workloads. They show how these programs behave on one machine and say nothing
about other machines, compilers or inputs.

## Setup

- CPU: AMD Ryzen 9 9950X (16 cores), Linux 6.8, one pinned core
  (`taskset -c 0`), other work on the machine not controlled.
- Rust: `cargo build --release --workspace` with the default release profile
  (`opt-level = 3`, no LTO),
  rustc 1.100.1.
- C: the original sources at the commit named in the README, built by
  `tools/difftest/oracle.sh` with gcc 13.3 as `-std=c11 -O2` and `-O3`, without
  other flags.
- Timer: hyperfine 1.18.0, `-N` (no shell), 2 warm-up runs and 15 timed runs
  per command. Before timing, every workload's output is compared with the
  reference output; the assembled `.bm` files of the assembler workloads are
  compared byte for byte.

## Reproduction

```
cargo build --release --workspace
tools/difftest/oracle.sh <bm checkout> <oracle dir>
tools/bench/all.sh <oracle dir> <results dir> [core]
tools/bench/native.sh [core]
```

`all.sh` writes one JSON file per workload (hyperfine's, with every run) and
`memory.tsv` (peak resident set size, the largest of 5 runs, from GNU `time`).
It needs `hyperfine` and `/usr/bin/time`. `native.sh` also needs `nasm` and
`ld`.

## Workloads

| Name | What it does |
| --- | --- |
| `vm-b1` | `bme` on a loop of 180,000,002 instructions: dispatch, stack and arithmetic |
| `vm-b3` | `bme` on a loop of 200,000,002 instructions with 64-bit memory reads and writes |
| `vm-fib` | `bme` on recursive `fib(32)`: `call`/`ret` and stack traffic |
| `asm-scopes` | `basm` on 1000 scopes, each with a constant and an assertion |
| `asm-macros` | `basm` on 1000 macro expansions, each in its own scope |
| `asm-deferred` | `basm` on 300 scopes of deferred label and constant references |
| `asm-prime` | `basm` on `examples/basm/prime.basm` with the standard library |
| `bang-build-gol`, `bang-run-gol`, `bang-run-rule110` | `bang` compiling, and compiling and running, two examples |
| `debasm-prime`, `bmr-prime` | disassembling and running the assembled `prime` example |

The `asm-*` inputs grow the binding tables of one assembly; they are the
workloads where the C assembler's lookup cost grows with the number of
bindings. The sub-millisecond workloads are dominated by process start-up.

## Results (medians)

| Workload | C -O2 | C -O3 | Rust | Rust / C -O2 | Rust min - max |
| --- | --- | --- | --- | --- | --- |
| vm-b1 | 272.8 ms | 282.0 ms | 170.4 ms | 0.62 | 162.9 - 182.6 ms |
| vm-b3 | 348.4 ms | 350.2 ms | 201.6 ms | 0.58 | 200.2 - 206.8 ms |
| vm-fib | 148.8 ms | 142.2 ms | 103.0 ms | 0.69 | 101.7 - 105.4 ms |
| asm-scopes | 64.0 ms | 64.1 ms | 0.60 ms | 0.01 | 0.58 - 0.72 ms |
| asm-macros | 94.8 ms | 95.2 ms | 0.67 ms | 0.01 | 0.64 - 0.80 ms |
| asm-deferred | 18.3 ms | 18.5 ms | 0.46 ms | 0.03 | 0.44 - 0.60 ms |
| asm-prime | 0.63 ms | 0.61 ms | 0.43 ms | 0.68 | 0.42 - 0.48 ms |
| bang-build-gol | 0.69 ms | 0.67 ms | 0.41 ms | 0.60 | 0.40 - 0.51 ms |
| bang-run-gol | 3.59 ms | 3.44 ms | 2.15 ms | 0.60 | 1.94 - 2.80 ms |
| bang-run-rule110 | 1.00 ms | 0.97 ms | 0.56 ms | 0.56 | 0.52 - 0.75 ms |
| debasm-prime | 0.32 ms | 0.31 ms | 0.26 ms | 0.83 | 0.26 - 0.27 ms |
| bmr-prime | 0.33 ms | 0.32 ms | 0.26 ms | 0.81 | 0.26 - 0.29 ms |

Peak resident memory (kB): the VM workloads use about 2,000 (Rust) and 2,800
(C); `asm-scopes`, `asm-macros` and `asm-deferred` use 2,800, 2,800 and 2,600
for Rust against 316,000, 474,000 and 97,000 for C.

Runs of the same command vary by a few percent (the minimum and maximum are
in the table); the sub-millisecond workloads vary most. Ratios below 1.0 on
the sub-millisecond workloads are mostly start-up and allocation differences,
not instruction throughput.

## Native programs

`native.sh` assembles `b1`, `b3` and `fib` to Linux x86-64 text, with and
without `-checked`, and compares them with `bme` (8 timed runs, means).

| Program | `bme` | native | native, checked | checked / unchecked |
| --- | --- | --- | --- | --- |
| b1 | 174.9 ms | 43.1 ms | 43.7 ms | 1.014 |
| b3 | 216.6 ms | 50.0 ms | 51.9 ms | 1.038 |
| fib | 102.8 ms | 16.6 ms | 17.5 ms | 1.054 |

The cost of the checks depends on how much of a program is stack traffic and
memory access; these are three small programs.

## Limits

One machine, one compiler for each language, no cross-checking on another CPU
or operating system. hyperfine's own outlier warnings appear in the saved
output for the shortest commands.
