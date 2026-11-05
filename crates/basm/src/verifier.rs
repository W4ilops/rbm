//! The `-verify` pass: abstract execution of the straight-line code from the
//! entry point to `halt`, checking stack depth and exact operand types.

use bm::vm::STACK_CAPACITY;
use bm::{Op, Type};

use crate::assembler::Assembled;
use crate::source::{Error, Extra, Loc};

fn fail(loc: Loc, message: &[&[u8]]) -> Error {
    Error::msg(loc, message)
}

pub fn verify(asm: &Assembled) -> Result<(), Error> {
    let insts = &asm.program.insts;
    let entry = asm.program.entry as usize;
    if entry >= bm::format::PROGRAM_CAPACITY as usize {
        return Err(fail(
            asm.entry_location,
            &[b"entry point is an illegal instruction address"],
        ));
    }
    let mut stack: Vec<(Type, Loc)> = Vec::new();
    let mut ip = entry;
    loop {
        let Some(inst) = insts.get(ip) else {
            let at = asm.locations.last().copied().unwrap_or(asm.entry_location);
            return Err(fail(
                at,
                &[b"execution runs past the last instruction without reaching `halt`"],
            ));
        };
        let op = Op::ALL[inst.op as usize];
        let def = op.def();
        let at = asm.locations[ip];
        let push = |stack: &mut Vec<(Type, Loc)>, frame| {
            if stack.len() >= STACK_CAPACITY {
                return Err(fail(at, &[b"stack overflow"]));
            }
            stack.push(frame);
            Ok(())
        };
        let underflow = || fail(at, &[b"stack underflow"]);
        match op {
            Op::Halt => return Ok(()),
            Op::Nop => {}
            Op::Push => push(&mut stack, (asm.operand_types[ip], at))?,
            Op::Drop => {
                stack.pop().ok_or_else(underflow)?;
            }
            Op::Dup | Op::Swap => {
                let operand_type = asm.operand_types[ip];
                if operand_type != Type::UnsignedInt {
                    return Err(fail(
                        at,
                        &[
                            b"TYPE CHECK ERROR! Instruction `",
                            def.name.as_bytes(),
                            b"` expected an operand of the type `Unsigned_Int`, but found `",
                            operand_type.name().as_bytes(),
                            b"`",
                        ],
                    ));
                }
                let depth = inst.operand as usize;
                if inst.operand >= stack.len() as u64 {
                    return Err(underflow());
                }
                let from = stack.len() - 1 - depth;
                if op == Op::Dup {
                    let frame = stack[from];
                    push(&mut stack, frame)?;
                } else {
                    let top = stack.len() - 1;
                    stack.swap(from, top);
                }
            }
            Op::Jmp | Op::JmpIf | Op::Ret | Op::Call | Op::Native => {
                return Err(fail(
                    at,
                    &[
                        b"verification for instruction `",
                        def.name.as_bytes(),
                        b"` is not implemented yet",
                    ],
                ));
            }
            _ => {
                for expected in def.input.iter().rev() {
                    let (found, introduced) = stack.pop().ok_or_else(underflow)?;
                    if found != *expected {
                        let mut e = fail(
                            at,
                            &[
                                b"TYPE CHECK ERROR! Instruction `",
                                def.name.as_bytes(),
                                b"` expected `",
                                expected.name().as_bytes(),
                                b"`, but found `",
                                found.name().as_bytes(),
                                b"`",
                            ],
                        );
                        e.extra.push(Extra::At {
                            loc: introduced,
                            level: "NOTE",
                            text: b"the argument was introduced here".as_slice().into(),
                        });
                        return Err(e);
                    }
                }
                for out in def.output {
                    push(&mut stack, (*out, at))?;
                }
            }
        }
        ip += 1;
    }
}
