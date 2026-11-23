# Differences from the original

The documents in this directory come from tsoding/bm and are unchanged. This
file lists where this implementation behaves differently from the original, on
purpose. Everything not listed here is meant to behave identically, down to
diagnostics and output bytes, and is checked against the original's C
programs.

## Machine

- `native` with an id equal to the number of installed natives is
  `ERR_ILLEGAL_OPERAND`. The original reads past the table and reports
  `ERR_NULL_NATIVE`.
- Arithmetic that is undefined in C faults or wraps with a defined result
  (`MIN / -1` is `ERR_ARITHMETIC_OVERFLOW`, shifts by 64 or more are faults, and
  so on). The conversion `f2u` of a negative float wraps through `i64`.
- An unlisted error code returned by a native is `ERR_UNKNOWN_NATIVE_ERROR`.

## Assembler

- Nesting is limited: blocks and macro calls 128 deep, parentheses 128, and
  expressions 1024 high, where the original recurses until it overflows its
  stack.
- The capacity limits on bindings, macros and deferred items are gone; the
  program (1024 instructions) and memory image (640000 bytes) limits stay.
- A malformed number literal stops the assembly at the first error.
- `%include` depth is limited to 69.
- Assembly for native targets (`-t nasm-...`, `-t gas-freebsd-arm64`) is
  generated from the same instruction table. `divi`, `modi`, the float
  comparisons and `f2i`/`f2u` differ from the original's text because the
  original's code is wrong for negative operands and NaN. Only `native write`
  can be compiled natively.

## Bang

- Nesting is limited to 128 blocks, 128 parentheses or call arguments and an
  expression height of 512 (the original overflows its stack).
- Taking the address of a variable that does not exist is a diagnostic
  (`ptr(x)`), where the original crashes.
- `bang build` accepts `-werror`, as its usage text says. The original takes
  it for the input file name.
- Programs that overflow the instruction or memory capacity are diagnostics,
  where the original stops on an assertion.

## Debugger

- Any breakpoint can be deleted. The original stops on an assertion unless it
  is the first one.
- More than 256 breakpoints is an error message.
- Like the original, the debugger loads no symbols, so labels are not
  accepted by `b`, `d` and `x`.
