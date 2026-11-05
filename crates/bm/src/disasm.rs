//! The text form of a program that upstream's `debasm` prints: `%native`
//! lines, the memory image as one `%const` string, an entry marker, and one
//! line per instruction with its operand shown in every interpretation.
//!
//! Where upstream aborts on an assertion (an opcode outside the table, a
//! `native` operand beyond the external names) this returns a [`DisasmError`]
//! and no text. Everything else is byte for byte what the C program prints,
//! including its quirks: `"` and `\` in memory are written as they are, and
//! the floating-point and pointer notations are those of C's `%lf` and `%p`.

use std::fmt;
use std::io::Write;

use crate::format::Program;
use crate::inst::Op;
use crate::types::{Type, Word};

#[derive(Debug, PartialEq, Eq)]
pub enum DisasmError {
    UnknownOpcode {
        at: usize,
        opcode: u32,
    },
    NativeOutOfRange {
        at: usize,
        id: u64,
        externals: usize,
    },
}

impl fmt::Display for DisasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            DisasmError::UnknownOpcode { at, opcode } => {
                write!(f, "instruction {at} has unknown opcode {opcode}")
            }
            DisasmError::NativeOutOfRange { at, id, externals } => write!(
                f,
                "instruction {at} calls native {id}, but the file declares {externals} external natives"
            ),
        }
    }
}

impl std::error::Error for DisasmError {}

/// C's `%lf`: six decimals, `inf`, and `nan` with the sign bit shown.
pub fn c_float(x: f64) -> String {
    match (x.is_nan(), x.is_infinite(), x.is_sign_negative()) {
        (true, _, negative) => if negative { "-nan" } else { "nan" }.into(),
        (_, true, negative) => if negative { "-inf" } else { "inf" }.into(),
        _ => format!("{x:.6}"),
    }
}

/// glibc's `%p`.
pub fn c_pointer(w: u64) -> String {
    if w == 0 {
        "(nil)".into()
    } else {
        format!("{w:#x}")
    }
}

/// The stack as upstream's `bm_dump_stack` prints it.
pub fn dump_stack(out: &mut impl Write, stack: &[Word]) -> std::io::Result<()> {
    writeln!(out, "Stack:")?;
    if stack.is_empty() {
        return writeln!(out, "  [empty]");
    }
    for w in stack {
        writeln!(
            out,
            "  u64: {}, i64: {}, f64: {}, ptr: {}",
            w.as_u64(),
            w.as_i64(),
            c_float(w.as_f64()),
            c_pointer(w.as_u64())
        )?;
    }
    Ok(())
}

pub fn disassemble(p: &Program) -> Result<Vec<u8>, DisasmError> {
    let mut out = Vec::new();
    let io = "writing to a Vec cannot fail";
    for name in &p.externals {
        out.extend_from_slice(b"%native ");
        out.extend_from_slice(name.as_bytes());
        out.push(b'\n');
    }
    out.extend_from_slice(b"%const MEMORY = \"");
    for &b in &p.memory {
        // `"` and `\` would end the string or start an escape when read back,
        // and the original assembler also starts a comment at `;` inside a
        // string, so these three are written as hexadecimal escapes.
        if (32..127).contains(&b) && !matches!(b, b'"' | b'\\' | b';') {
            out.push(b);
        } else {
            write!(out, "\\x{b:02x}").expect(io);
        }
    }
    out.extend_from_slice(b"\"\n%assert MEMORY == 0\n");

    for (at, inst) in p.insts.iter().enumerate() {
        let def = Op::from_u32(inst.op)
            .ok_or(DisasmError::UnknownOpcode {
                at,
                opcode: inst.op,
            })?
            .def();
        if at as u64 == p.entry {
            out.extend_from_slice(b"%entry main:\n");
        }
        write!(out, "    {}", def.name).expect(io);
        let w = inst.operand;
        match def.operand {
            None => {}
            Some(Type::NativeId) => {
                let name = usize::try_from(w)
                    .ok()
                    .and_then(|i| p.externals.get(i))
                    .ok_or(DisasmError::NativeOutOfRange {
                        at,
                        id: w,
                        externals: p.externals.len(),
                    })?;
                out.push(b' ');
                out.extend_from_slice(name.as_bytes());
            }
            Some(ty) => {
                let shown = match ty {
                    Type::UnsignedInt | Type::Any => format!(" {w}"),
                    _ => format!(" {}({w})", ty.name()),
                };
                write!(
                    out,
                    "{shown} ;; i64: {}, f64: {}, ptr: {}",
                    w as i64,
                    c_float(f64::from_bits(w)),
                    c_pointer(w)
                )
                .expect(io);
            }
        }
        out.push(b'\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_notations() {
        assert_eq!(c_float(1.5), "1.500000");
        assert_eq!(c_float(-0.0), "-0.000000");
        assert_eq!(c_float(f64::INFINITY), "inf");
        assert_eq!(c_float(f64::NEG_INFINITY), "-inf");
        assert_eq!(c_float(f64::NAN), "nan");
        assert_eq!(c_float(-f64::NAN), "-nan");
        assert_eq!(c_float(1e-9), "0.000000");
        assert_eq!(c_float(0.0000005), "0.000000");
        assert_eq!(c_float(0.0000015), "0.000002");
        assert_eq!(c_pointer(0), "(nil)");
        assert_eq!(c_pointer(255), "0xff");
    }
}
