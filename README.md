# rbm

A Rust implementation of the BM virtual machine, its assembler (BASM), debugger
(BDB) and the Bang compiler. Programs are assembled to `.bm` bytecode, run
under the VM or the debugger, or translated to NASM or GNU assembler text for
native executables.

This is a port of [tsoding/bm](https://github.com/tsoding/bm), written against
upstream commit `6384b3d7e8364370a9a3eff348cc10ad0c0b51ae`. It reads and writes
the same `.bm` files, and for valid input it is checked to give the same
results as the C programs. It is not a byte-for-byte clone: some diagnostics
differ and some inputs that crash the C programs are handled. See
[Compatibility](#compatibility).

## Build

Requires Rust 1.85 or newer and a 64-bit Unix host. The only dependency is
`libloading`.

```
cargo build --release
```

The executables are written to `target/release/`.

## Quick start

From the repository root:

```
./target/release/basm -I crates/basm/lib -o hello.bm examples/basm/hello.basm
./target/release/bme hello.bm
./target/release/bang run examples/bang/hello.bang
```

`bme` prints `Hello, World` five times. `bang run` prints `False` (the text in the
`true` branch of the example) and `Hello, Bang!`.

## Executables

| Program | Purpose |
| --- | --- |
| `basm` | assemble `.basm` to `.bm`, or to assembler text for a native target (`-t list` shows them) |
| `bme` | run a `.bm` file; `-l N` limits the steps, `-n lib.so` loads native functions |
| `bmr` | run a `.bm` file and compare its output with an expected-output file |
| `bang` | `bang run` and `bang build` for Bang sources |
| `debasm` | disassemble a `.bm` file |
| `bdb` | debugger for `.bm` files |
| `basm2dot`, `expr2dot` | Graphviz output for a parsed source or expression |

## Native compilation

`basm` and `bang build` can write assembler text for x86-64 NASM (Linux,
FreeBSD, Windows, macOS) and arm64 GNU assembler (FreeBSD). On Linux x86-64:

```
./target/release/bang build -t nasm-linux-x86-64 -o hello.asm examples/bang/hello.bang
nasm -f elf64 hello.asm -o hello.o
ld hello.o -o hello
./hello
```

The program prints the same two lines as `bang run`.

Native programs support the `write` native only. By default they have no
runtime checks: a division by zero, a stray jump or an out-of-range memory
access is not diagnosed. With `-checked` (accepted by `basm` and `bang build`
for native targets) the program faults as the VM does, prints `ERROR:
<ERR_NAME>` and exits with status 1.

Checked and unchecked x86-64 Linux output is assembled, linked and run by the
tests, and compared with the VM. The text for the other targets is generated
from the same code and checked with `nasm` (all x86-64 formats) and `clang`
(arm64), but has not been run.

## Native libraries

`bme -n lib.so` loads functions named `bm_<name>` from a shared object, built
against upstream's `bm.h`; the `Bm` structure has the same layout. Libraries are
trusted code and run with the privileges of the process. `examples/sdl` has
upstream's SDL2 library and its BASM program. With the SDL2 development files
installed:

```
cc -fPIC -shared -I <bm checkout>/bm/src -I <bm checkout>/common \
    examples/sdl/bm_sdl.c $(sdl2-config --cflags --libs) -o libbm_sdl.so
```

The program opens a window and runs until it is closed. It reads
`./assets/tsodinW.raw` relative to the directory where it is assembled, so
copy `examples/sdl/tsodinW.raw` to `assets/` there first. It has been run only
with SDL's `dummy` video driver, which draws nothing.

## Test

```
cargo test --workspace
```

The native tests need `nasm` and `ld`; they skip when `nasm` is missing. The
`tools/difftest` program compares the executables with the C originals built
from a checkout of upstream outside this tree:

```
tools/difftest/oracle.sh <bm checkout> <oracle dir>
cargo run --release -p difftest -- baseline --upstream <bm checkout> --oracle <oracle dir>
```

The checkout must be at the commit named above. `difftest` runs one suite per
invocation (`baseline`, `format`, `vm`, `cli`, `native`, `fuzz`, `debasm`,
`lex`, `expr`, `stmt`, `asm`, `basm`, `e2e`, `nasm`, `bang`, `bdb`); `robust`
needs no checkout.

`tools/bench` has the timing scripts. Results depend on the machine and
workload and are not summarized here.

## Platforms

Tested on Linux x86-64. `basm` and `bang` need a Unix host. Running native
output for other targets, and running anything on macOS, FreeBSD or arm64, has
not been done.

## Compatibility

[`docs/differences.md`](docs/differences.md) lists the deliberate differences:
defined results for operations that are undefined in C, nesting limits where
the C programs overflow their stack, and corrected native code for a few
instructions. On the differential corpora, valid programs assemble to
byte-identical `.bm` files and run with identical output, and diagnostics match
the C programs except where `docs/differences.md` says otherwise.

## License

MIT, as the original; see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
Copyright 2020 Alexey Kutepov. The debugger follows bdb by Nico Sonack and
Alexey Kutepov.
