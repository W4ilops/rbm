//! The 64-opcode instruction set and its static type signatures
//! (`inst_defs[]` in `bm/src/bm.c`).

use crate::types::Type;

/// Static description of an opcode: assembly mnemonic, operand type if it
/// takes one, and the stack types it consumes (bottom first) and produces.
#[derive(Debug, PartialEq, Eq)]
pub struct InstDef {
    pub name: &'static str,
    pub operand: Option<Type>,
    pub input: &'static [Type],
    pub output: &'static [Type],
}

macro_rules! operand {
    () => {
        None
    };
    ($t:ident) => {
        Some(Type::$t)
    };
}

// One row per opcode, in bytecode order. The enum, `Op::ALL` and `INST_DEFS`
// all come from this list so they cannot drift apart.
macro_rules! ops {
    ($($variant:ident $name:literal [$($operand:ident)?] [$($in:ident),*] -> [$($out:ident),*];)*) => {
        /// Opcode numbers as stored in `.bm` files.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u32)]
        pub enum Op {
            $($variant),*
        }

        impl Op {
            pub const ALL: [Op; OP_COUNT] = [$(Op::$variant),*];
        }

        pub const INST_DEFS: [InstDef; OP_COUNT] = [$(InstDef {
            name: $name,
            operand: operand!($($operand)?),
            input: &[$(Type::$in),*],
            output: &[$(Type::$out),*],
        }),*];
    };
}

pub const OP_COUNT: usize = 64;

ops! {
    Nop     "nop"     []            [] -> [];
    Push    "push"    [Any]         [] -> [];
    Drop    "drop"    []            [Any] -> [];
    Dup     "dup"     [UnsignedInt] [] -> [];
    Swap    "swap"    [UnsignedInt] [] -> [];
    PlusI   "plusi"   []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    MinusI  "minusi"  []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    MultI   "multi"   []            [SignedInt, SignedInt] -> [SignedInt];
    DivI    "divi"    []            [SignedInt, SignedInt] -> [SignedInt];
    ModI    "modi"    []            [SignedInt, SignedInt] -> [SignedInt];
    MultU   "multu"   []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    DivU    "divu"    []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    ModU    "modu"    []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    PlusF   "plusf"   []            [Float, Float] -> [Float];
    MinusF  "minusf"  []            [Float, Float] -> [Float];
    MultF   "multf"   []            [Float, Float] -> [Float];
    DivF    "divf"    []            [Float, Float] -> [Float];
    Jmp     "jmp"     [InstAddr]    [] -> [];
    JmpIf   "jmp_if"  [InstAddr]    [] -> [];
    Ret     "ret"     []            [InstAddr] -> [];
    Call    "call"    [InstAddr]    [] -> [InstAddr];
    Native  "native"  [NativeId]    [] -> [];
    Halt    "halt"    []            [] -> [];
    Not     "not"     []            [Bool] -> [Bool];
    EqI     "eqi"     []            [SignedInt, SignedInt] -> [Bool];
    GeI     "gei"     []            [SignedInt, SignedInt] -> [Bool];
    GtI     "gti"     []            [SignedInt, SignedInt] -> [Bool];
    LeI     "lei"     []            [SignedInt, SignedInt] -> [Bool];
    LtI     "lti"     []            [SignedInt, SignedInt] -> [Bool];
    NeI     "nei"     []            [SignedInt, SignedInt] -> [Bool];
    EqU     "equ"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    GeU     "geu"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    GtU     "gtu"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    LeU     "leu"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    LtU     "ltu"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    NeU     "neu"     []            [UnsignedInt, UnsignedInt] -> [Bool];
    EqF     "eqf"     []            [Float, Float] -> [Bool];
    GeF     "gef"     []            [Float, Float] -> [Bool];
    GtF     "gtf"     []            [Float, Float] -> [Bool];
    LeF     "lef"     []            [Float, Float] -> [Bool];
    LtF     "ltf"     []            [Float, Float] -> [Bool];
    NeF     "nef"     []            [Float, Float] -> [Bool];
    AndB    "andb"    []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    OrB     "orb"     []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    Xor     "xor"     []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    Shr     "shr"     []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    Shl     "shl"     []            [UnsignedInt, UnsignedInt] -> [UnsignedInt];
    NotB    "notb"    []            [UnsignedInt] -> [UnsignedInt];
    Read8U  "read8u"  []            [MemAddr] -> [UnsignedInt];
    Read16U "read16u" []            [MemAddr] -> [UnsignedInt];
    Read32U "read32u" []            [MemAddr] -> [UnsignedInt];
    Read64U "read64u" []            [MemAddr] -> [UnsignedInt];
    Read8I  "read8i"  []            [MemAddr] -> [SignedInt];
    Read16I "read16i" []            [MemAddr] -> [SignedInt];
    Read32I "read32i" []            [MemAddr] -> [SignedInt];
    Read64I "read64i" []            [MemAddr] -> [SignedInt];
    Write8  "write8"  []            [MemAddr, UnsignedInt] -> [];
    Write16 "write16" []            [MemAddr, UnsignedInt] -> [];
    Write32 "write32" []            [MemAddr, UnsignedInt] -> [];
    Write64 "write64" []            [MemAddr, UnsignedInt] -> [];
    I2F     "i2f"     []            [SignedInt] -> [Float];
    U2F     "u2f"     []            [UnsignedInt] -> [Float];
    F2I     "f2i"     []            [Float] -> [SignedInt];
    F2U     "f2u"     []            [Float] -> [UnsignedInt];
}

impl Op {
    /// Decodes a stored opcode. `.bm` files may contain values outside the
    /// range; those fault only when executed, so callers keep the raw `u32`.
    pub fn from_u32(n: u32) -> Option<Op> {
        Op::ALL.get(n as usize).copied()
    }

    pub fn from_name(name: &str) -> Option<Op> {
        Op::ALL.into_iter().find(|op| op.def().name == name)
    }

    pub fn def(self) -> &'static InstDef {
        &INST_DEFS[self as usize]
    }
}
