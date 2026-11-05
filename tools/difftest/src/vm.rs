//! VM differential: the Rust `Vm` against the reference `bm_execute_program`.
//!
//! Two phases. The first runs one instruction of every opcode (plus two
//! illegal ones) over a pool of boundary values; opcodes that read only the
//! top of the stack, or nothing, get correspondingly fewer stacks. The second
//! runs seeded multi-instruction programs built from self-contained templates
//! (arithmetic, division, shifts, stack shuffling, memory, floats, branches,
//! calls, loops, natives) so that instruction families interact through the
//! stack and memory. Both compare the error, `ip`, halt flag, stack, and the
//! first and last 128 bytes of memory.
//!
//! The reference is compiled with ASan and UBSan and any report aborts the
//! run, so a case that reaches undefined behaviour in C is detected, not
//! assumed away. Single-instruction cases in the undefined domain, or where
//! the port deliberately differs from defined upstream behaviour, are filtered
//! out by `reference_defines`; `crates/bm/tests/vm.rs` covers those. The
//! templates avoid the undefined domain by construction (shift counts below
//! 64, divisors never -1, signed products of small literals, float casts only
//! of small values, memory operands that fit).

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use bm::vm::BmLayout;
use bm::{Bm, Op, Program, RawInst, Vm, Word};

use crate::check_upstream;
use crate::proc::{self, Bounded, Error};

pub(crate) const MEMORY_END: u64 = 640_000;
/// Seed and size of the multi-instruction phase; a failure prints the case, so
/// it can be replayed, and changing either changes the case list.
const SEED: u64 = 0x5eed_b0b5_2026;
const PROGRAMS: usize = 3000;

/// The natives registered in every case; `vm_driver.c` defines the same three.
unsafe extern "C" fn push42(vm: *mut Bm) -> u32 {
    // SAFETY: the machine passes itself, valid and exclusive.
    let vm = unsafe { &mut *vm };
    u32::from(vm.push(Word::from_u64(42)).is_err())
}

unsafe extern "C" fn always_underflow(_: *mut Bm) -> u32 {
    bm::Fault::StackUnderflow.code()
}

unsafe extern "C" fn always_div_by_zero(_: *mut Bm) -> u32 {
    bm::Fault::DivByZero.code()
}

pub(crate) const NATIVE_FNS: [bm::Native; 3] = [push42, always_underflow, always_div_by_zero];
pub(crate) const NATIVES: u64 = 3;

/// Hash of the first and last 128 bytes: every address the cases touch.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

#[derive(Clone, Debug)]
pub(crate) struct Case {
    pub insts: Vec<(u32, u64)>,
    pub stack: Vec<u64>,
    pub mem: Vec<(usize, u8)>,
    pub limit: i32,
}

impl Case {
    pub(crate) fn line(&self) -> String {
        let mut s = format!("{:x}", self.insts.len());
        for (op, operand) in &self.insts {
            let _ = write!(s, " {op:x} {operand:x}");
        }
        let _ = write!(s, " {:x}", self.stack.len());
        for w in &self.stack {
            let _ = write!(s, " {w:x}");
        }
        let _ = write!(s, " {:x}", self.mem.len());
        for (a, b) in &self.mem {
            let _ = write!(s, " {a:x} {b:x}");
        }
        let _ = write!(s, " {}", self.limit);
        s
    }

    pub(crate) fn program(&self) -> Program {
        Program {
            entry: 0,
            insts: self
                .insts
                .iter()
                .map(|&(op, operand)| RawInst { op, operand })
                .collect(),
            memory: vec![],
            memory_capacity: 0,
            externals: vec![],
        }
    }

    /// A machine in the case's initial state.
    pub(crate) fn machine(&self) -> Vm {
        let mut vm = Vm::new();
        vm.load(&self.program()).expect("fits");
        for native in NATIVE_FNS {
            vm.push_native(native).expect("fits");
        }
        for &w in &self.stack {
            vm.push(Word::from_u64(w)).expect("fits");
        }
        for &(a, b) in &self.mem {
            vm.memory_mut()[a] = b;
        }
        vm
    }

    /// The result line the driver would print.
    pub(crate) fn run_rust(&self) -> String {
        let mut vm = self.machine();
        let err = vm.run(self.limit).err().map_or("ERR_OK", |e| e.name());
        let mut s = format!(
            "{err} {:x} {} {}",
            vm.ip(),
            u8::from(vm.is_halted()),
            vm.stack().len()
        );
        for w in vm.stack() {
            let _ = write!(s, " {:x}", w.as_u64());
        }
        let mem = vm.memory();
        let _ = write!(
            s,
            " {:x} {:x}",
            fnv(&mem[..128]),
            fnv(&mem[mem.len() - 128..])
        );
        s
    }
}

pub(crate) fn pool() -> Vec<u64> {
    let f = |x: f64| x.to_bits();
    vec![
        0,
        1,
        2,
        3,
        7,
        63,
        64,
        u64::MAX,
        i64::MIN as u64,
        i64::MAX as u64,
        639_992,
        639_999,
        640_000,
        f(1.5),
        f(-2.5),
        f(f64::INFINITY),
        f(f64::NAN),
        f(-0.0),
        f(1e19),
    ]
}

/// The intentional difference (named by its behaviour) that applies when the
/// reference's behaviour for this instruction is undefined or differs from the
/// port's on purpose; `None` when the reference defines it and the port agrees.
/// `top` and `below` are the top two stack words, 0 where absent.
pub(crate) fn deviation(
    op: u32,
    operand: u64,
    sp: u64,
    top: u64,
    below: u64,
) -> Option<&'static str> {
    let op = Op::from_u32(op)?;
    let in_i64_range = |w: u64| {
        let x = f64::from_bits(w);
        x.is_finite() && (i64::MIN as f64..-(i64::MIN as f64)).contains(&x)
    };
    let (d, defined) = match op {
        // `dup` with an operand above the depth reads out of bounds in C, unless full.
        Op::Dup => ("dup-depth", sp >= 1024 || operand <= sp),
        // The reference tests the top for zero before the depth, and reads
        // below the stack when empty. Defined and equal: two operands, or one
        // non-zero operand (both report an underflow).
        Op::DivI | Op::DivU | Op::ModI | Op::ModU if sp < 2 && !(sp == 1 && top != 0) => {
            ("div-operand-order", false)
        }
        Op::DivI | Op::ModI => (
            "min-divided-by-minus-one",
            !(below as i64 == i64::MIN && top as i64 == -1),
        ),
        Op::MultI => (
            "signed-multiply-overflow",
            sp < 2 || (below as i64).checked_mul(top as i64).is_some(),
        ),
        Op::Shl | Op::Shr => ("shift-count", sp < 2 || top < 64),
        Op::Read16U | Op::Read16I => (
            "read-bounds",
            sp < 1 || top >= MEMORY_END || top + 2 <= MEMORY_END,
        ),
        Op::Read32U | Op::Read32I => (
            "read-bounds",
            sp < 1 || top >= MEMORY_END || top + 4 <= MEMORY_END,
        ),
        Op::Read64U | Op::Read64I => (
            "read-bounds",
            sp < 1 || top >= MEMORY_END || top + 8 <= MEMORY_END,
        ),
        Op::F2I => ("f2i-range", sp < 1 || in_i64_range(top)),
        // The port defines positive values up to 2^64 and infinity; the
        // reference is compared only where it is defined.
        Op::F2U => ("f2u-range", sp < 1 || in_i64_range(top)),
        // An id equal to the native count passes upstream's `>` guard and hits
        // an empty slot there; this port rejects it.
        Op::Native => ("native-id", operand != NATIVES),
        _ => return None,
    };
    (!defined).then_some(d)
}

/// True when the reference defines its behaviour for this case and no
/// intentional difference changes it.
fn reference_defines(c: &Case) -> bool {
    let (op, operand) = c.insts[0];
    let n = c.stack.len();
    let word = |back: usize| if n >= back { c.stack[n - back] } else { 0 };
    deviation(op, operand, n as u64, word(1), word(2)).is_none()
}

/// How much of the stack an instruction can observe, which decides how many
/// stack shapes are worth running it on.
fn stack_shapes(op: u32) -> usize {
    use Op::*;
    match Op::from_u32(op) {
        // Never read the stack (or fault before looking at it).
        None | Some(Nop | Halt | Jmp) => 0,
        // Look at the depth and the top word only.
        Some(
            Push | Drop | Call | Ret | JmpIf | Native | Not | NotB | I2F | U2F | F2I | F2U | Read8U
            | Read16U | Read32U | Read64U | Read8I | Read16I | Read32I | Read64I,
        ) => 1,
        _ => 2,
    }
}

fn singles() -> Vec<Case> {
    let pool = pool();
    let empty: Vec<u64> = vec![];
    let full: Vec<u64> = (0..1024).collect();
    // Shape 0: depth hardly matters. Shape 1: depth and top. Shape 2: top two
    // words, a few deeper stacks, and both capacity edges.
    let shape0 = vec![empty.clone(), vec![7]];
    let mut shape1 = vec![empty.clone()];
    shape1.extend(pool.iter().map(|&a| vec![a]));
    shape1.push((0..1023).collect());
    shape1.push(full.clone());
    let mut shape2 = shape1.clone();
    for &a in &pool {
        for &b in &pool {
            shape2.push(vec![a, b]);
        }
    }
    shape2.push(vec![5, 6, 7]);
    let shapes = [shape0, shape1, shape2];

    let mem = base_memory();
    let mut out = Vec::new();
    let ops: Vec<u32> = Op::ALL
        .iter()
        .map(|&o| o as u32)
        .chain([64, 1000])
        .collect();
    for op in ops {
        let has_operand = Op::from_u32(op).is_some_and(|o| o.def().operand.is_some());
        let operands: &[u64] = if has_operand {
            &[0, 1, 2, 3, 4, 1023, 1024, u64::MAX]
        } else {
            &[0]
        };
        for &operand in operands {
            for stack in &shapes[stack_shapes(op)] {
                for limit in [1, 3] {
                    let c = Case {
                        // The instruction under test, then a nop and a halt so
                        // jumps and fall-through both reach a defined end.
                        insts: vec![(op, operand), (Op::Nop as u32, 0), (Op::Halt as u32, 0)],
                        stack: stack.clone(),
                        mem: mem.clone(),
                        limit,
                    };
                    if reference_defines(&c) {
                        out.push(c);
                    }
                }
            }
        }
    }
    out
}

/// Bytes at both ends of memory, which every case hashes.
pub(crate) fn base_memory() -> Vec<(usize, u8)> {
    let mut mem: Vec<(usize, u8)> = (0..16).map(|i| (i, 0xf0 ^ (i as u8 * 13))).collect();
    mem.extend((0..16).map(|i| (640_000 - 16 + i, 0x81 + (i as u8 * 7))));
    mem
}

/// xorshift64*: deterministic and dependency free.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub(crate) fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())]
    }
}

/// One self-contained piece of a program: it pushes its own operands, so the
/// stack below it can be anything, and stays inside the defined domain.
fn e(out: &mut Vec<(u32, u64)>, op: Op, operand: u64) {
    out.push((op as u32, operand));
}

fn template(r: &mut Rng, out: &mut Vec<(u32, u64)>) {
    use Op::*;
    let big = pool();
    let small = [0u64, 1, 2, 3, 5, 7, 100, 1000];
    match r.below(12) {
        0 => {
            let ops = [
                PlusI, MinusI, MultU, AndB, OrB, Xor, EqI, GeI, GtI, LeI, LtI, NeI, EqU, GeU, GtU,
                LeU, LtU, NeU, EqF, GeF, GtF, LeF, LtF, NeF, PlusF, MinusF, MultF, DivF,
            ];
            e(out, Push, r.pick(&big));
            e(out, Push, r.pick(&big));
            e(out, r.pick(&ops), 0);
        }
        1 => {
            e(out, Push, r.pick(&big));
            e(out, Push, r.pick(&[0, 1, 2, 3, 7]));
            e(out, r.pick(&[DivI, DivU, ModI, ModU]), 0);
        }
        2 => {
            e(out, Push, r.pick(&big));
            e(out, Push, r.pick(&[0, 1, 5, 31, 63]));
            e(out, r.pick(&[Shl, Shr]), 0);
        }
        3 => {
            e(out, Push, r.pick(&small));
            e(out, Push, (r.pick(&small) as i64).wrapping_neg() as u64);
            e(out, MultI, 0);
        }
        4 => {
            e(out, Push, r.pick(&big));
            e(out, Push, r.pick(&big));
            match r.below(5) {
                0 => e(out, Dup, r.below(2) as u64),
                1 => e(out, Swap, r.below(2) as u64),
                2 => e(out, Drop, 0),
                3 => e(out, NotB, 0),
                _ => e(out, Not, 0),
            }
        }
        5 => {
            let (write, reads, width) = r.pick(&[
                (Write8, [Read8U, Read8I], 1u64),
                (Write16, [Read16U, Read16I], 2),
                (Write32, [Read32U, Read32I], 4),
                (Write64, [Read64U, Read64I], 8),
            ]);
            let addr = r.pick(&[
                0,
                1,
                8,
                63,
                64,
                MEMORY_END - width,
                MEMORY_END - 16,
                MEMORY_END,
            ]);
            e(out, Push, addr);
            e(out, Push, r.pick(&big));
            e(out, write, 0);
            e(out, Push, addr);
            e(out, r.pick(&reads), 0);
        }
        6 => {
            e(out, Push, r.pick(&small));
            e(out, r.pick(&[I2F, U2F]), 0);
            e(out, Push, r.pick(&small));
            e(out, I2F, 0);
            e(out, r.pick(&[PlusF, MinusF, MultF, LtF, GeF]), 0);
            if r.below(2) == 0 {
                e(out, Push, r.pick(&small));
                e(out, I2F, 0);
                e(out, r.pick(&[F2I, F2U]), 0);
            }
        }
        7 => {
            // A forward branch over the next template.
            e(out, Push, r.pick(&[0, 1, 5]));
            let at = out.len();
            out.push((JmpIf as u32, 0));
            let (a, b) = (r.pick(&big), r.pick(&big));
            out.push((Push as u32, a));
            out.push((Push as u32, b));
            out.push((PlusI as u32, 0));
            out[at].1 = out.len() as u64;
        }
        8 => {
            // A counting loop; leaves the counter on the stack.
            e(out, Push, 0);
            let top = out.len() as u64;
            e(out, Push, 1);
            e(out, PlusI, 0);
            e(out, Dup, 0);
            e(out, Push, 1 + r.below(5) as u64);
            e(out, LtU, 0);
            e(out, JmpIf, top);
        }
        9 => e(out, Native, r.below(3) as u64),
        10 => {
            // Call the subroutine at the end of the program (patched later).
            e(out, Call, u64::MAX);
        }
        _ => {
            e(out, Push, r.pick(&big));
            e(out, r.pick(&[Drop, Nop]), 0);
        }
    }
}

fn sequences() -> Vec<Case> {
    let mut r = Rng(SEED);
    let big = pool();
    (0..PROGRAMS)
        .map(|_| {
            let mut insts = Vec::new();
            for _ in 0..2 + r.below(10) {
                template(&mut r, &mut insts);
            }
            if r.below(10) != 0 {
                insts.push((Op::Halt as u32, 0));
                // The subroutine, after the halt: balanced, so the return
                // address stays on top for `ret`.
                let sub = insts.len() as u64;
                for inst in insts.iter_mut().filter(|i| i.0 == Op::Call as u32) {
                    inst.1 = sub;
                }
                insts.push((Op::Push as u32, r.pick(&big)));
                insts.push((Op::Push as u32, r.pick(&big)));
                insts.push((r.pick(&[Op::PlusI, Op::Xor, Op::MultU]) as u32, 0));
                insts.push((Op::Drop as u32, 0));
                insts.push((Op::Ret as u32, 0));
            } else {
                // No halt and no subroutine: the run falls off the end.
                for inst in insts.iter_mut().filter(|i| i.0 == Op::Call as u32) {
                    *inst = (Op::Nop as u32, 0);
                }
            }
            let depth = r.below(4);
            Case {
                insts,
                stack: (0..depth).map(|_| r.pick(&big)).collect(),
                mem: base_memory(),
                limit: 300,
            }
        })
        .collect()
}

fn cases() -> Vec<Case> {
    let mut all = singles();
    all.extend(sequences());
    all
}

pub(crate) fn build_driver(up: &Path, dir: &Path) -> Result<std::path::PathBuf, Error> {
    let exe = dir.join("vm_driver_san");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/vm_driver.c");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let built = Command::new(cc)
        .current_dir(up)
        .args([
            "-std=c11",
            "-g",
            "-O1",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
        ])
        .args(["-Icommon", "-Ibm/src", "-o"])
        .arg(&exe)
        .arg(&src)
        .args(["common/sv.c", "bm/src/types.c", "bm/src/bm.c", "-lm"])
        .run_bounded(None, proc::BATCH)?;
    if built.status.success() {
        Ok(exe)
    } else {
        Err(format!(
            "driver build failed:\n{}",
            String::from_utf8_lossy(&built.stderr)
        )
        .into())
    }
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let dir = oracle.join("tmp-vm");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let exe = build_driver(up, &dir)?;
    let mut failures = Vec::new();

    // Layout: sizeof and every field offset, as the C compiler reports them.
    let layout = Command::new(&exe)
        .arg("layout")
        .run_bounded(None, proc::TOOL)?;
    let text = String::from_utf8_lossy(&layout.stdout);
    let mut c_layout = text.lines().map(|l| {
        let (k, v) = l.split_once(' ').unwrap_or((l, "0"));
        (k.to_owned(), v.parse::<usize>().unwrap_or(usize::MAX))
    });
    if c_layout.next() != Some(("sizeof".into(), std::mem::size_of::<bm::Bm>())) {
        failures.push("sizeof differs between the Rust and C `Bm`".to_owned());
    }
    let rust_layout = BmLayout::get().0;
    let c_fields: Vec<_> = c_layout.collect();
    if c_fields.len() != rust_layout.len()
        || c_fields
            .iter()
            .zip(rust_layout)
            .any(|((k, v), (rk, rv))| k != rk || *v != rv)
    {
        failures.push(format!(
            "field offsets differ: C {c_fields:?} Rust {rust_layout:?}"
        ));
    }

    let cases = cases();
    let mut input = String::new();
    for c in &cases {
        input.push_str(&c.line());
        input.push('\n');
    }
    let out = Command::new(&exe).run_bounded(Some(input.into_bytes()), proc::BATCH)?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let reference: Vec<&str> = stdout.lines().collect();
    if !out.status.success() || reference.len() != cases.len() {
        let at = reference.len();
        failures.push(format!(
            "reference driver stopped after {at} of {} cases ({}); case: {}\n{}",
            cases.len(),
            out.status,
            cases.get(at).map_or(String::new(), Case::line),
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .take(12)
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let mut compared = 0;
    for (c, want) in cases.iter().zip(&reference) {
        let got = c.run_rust();
        compared += 1;
        if got != *want {
            if failures.len() < 12 {
                failures.push(format!(
                    "case {}\n  reference: {want}\n  rust:      {got}",
                    c.line()
                ));
            } else {
                failures.push(String::new());
            }
        }
    }
    for f in failures.iter().filter(|f| !f.is_empty()) {
        println!("FAIL {f}");
    }
    // How the seeded programs ended, to show they reach more than one outcome.
    let mut outcomes = std::collections::BTreeMap::<&str, usize>::new();
    for want in reference.iter().skip(cases.len().saturating_sub(PROGRAMS)) {
        *outcomes
            .entry(want.split(' ').next().unwrap_or(""))
            .or_default() += 1;
    }
    println!("seeded program outcomes: {outcomes:?}");
    println!(
        "{compared} VM cases compared ({} single instructions, {} seeded programs, seed {SEED:#x}), {} failures; layout checked",
        compared - PROGRAMS.min(compared),
        PROGRAMS.min(compared),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
