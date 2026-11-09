//! `bdb`: a line-oriented debugger for `.bm` files. Commands, messages and
//! prompts follow upstream, including its handling of a 32-byte input buffer:
//! a longer line is read as several commands, and a command is its first
//! letter, so `step` is `s`.
//!
//! The reference has no symbol table (it prints a notice instead), so there
//! are no labels: breakpoints are addresses and `x` takes numbers.

use std::io::{BufRead, Write};
use std::process::exit;

use bm::disasm::dump_stack;
use bm::natives;
use bm::{INST_DEFS, Native, Op, Program, Vm};

#[path = "../cli_common.rs"]
mod cli_common;

/// Size of the input buffer, terminator included.
const INPUT_CAPACITY: usize = 32;
const BREAKPOINTS_CAPACITY: usize = 256;

struct Breakpoint {
    addr: u64,
    /// The reference gives every breakpoint an empty label that it reports
    /// when the breakpoint is hit, until the program is next loaded: with no
    /// symbols to resolve it, the label is then dropped with a warning.
    labeled: bool,
    /// The breakpoint was just reported; the next time it is reached the
    /// program goes on.
    broken: bool,
}

/// What a command reports to the loop: only a command that returns `Ok` is
/// remembered for repetition.
#[derive(PartialEq)]
enum Outcome {
    Ok,
    Fail,
}

/// Standard input with `fgets`, `getchar` and `feof`.
struct Input<R> {
    reader: R,
    eof: bool,
}

impl<R: BufRead> Input<R> {
    fn getchar(&mut self) -> Option<u8> {
        let byte = match self.reader.fill_buf() {
            Ok([first, ..]) => *first,
            _ => {
                self.eof = true;
                return None;
            }
        };
        self.reader.consume(1);
        Some(byte)
    }

    /// Up to `INPUT_CAPACITY - 1` bytes, through a newline. `None` at the end
    /// of the input when nothing was read.
    fn fgets(&mut self) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        while line.len() < INPUT_CAPACITY - 1 {
            let Some(byte) = self.getchar() else { break };
            line.push(byte);
            if byte == b'\n' {
                break;
            }
        }
        (!line.is_empty()).then_some(line)
    }
}

struct Bdb<R> {
    vm: Vm,
    program_path: std::ffi::OsString,
    breakpoints: Vec<Breakpoint>,
    step_over: bool,
    call_depth: u32,
    input: Input<R>,
}

/// C `isspace`.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn trim(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|&b| !is_space(b)).unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|&b| !is_space(b))
        .map_or(start, |i| i + 1);
    &s[start..end]
}

/// `sv_chop_by_delim`: the text before `delim`; `s` keeps what follows it.
fn chop<'a>(s: &mut &'a [u8], delim: u8) -> &'a [u8] {
    let end = s.iter().position(|&b| b == delim).unwrap_or(s.len());
    let head = &s[..end];
    *s = &s[(end + 1).min(s.len())..];
    head
}

/// The text of a C string held in a buffer: up to the first NUL.
fn c_string(buf: &[u8]) -> &[u8] {
    &buf[..buf.iter().position(|&b| b == 0).unwrap_or(buf.len())]
}

/// `strtoull(s, &end, 10)` accepted only when it consumes all of `s`. An empty
/// text is 0; a sign is allowed, a minus wraps, and overflow saturates.
fn parse_word(s: &[u8]) -> Option<u64> {
    if s.is_empty() {
        return Some(0);
    }
    let rest = s
        .iter()
        .skip_while(|&&b| is_space(b))
        .copied()
        .collect::<Vec<_>>();
    let (negative, digits) = match rest.first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, &rest[..]),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = digits.iter().try_fold(0u64, |acc, &d| {
        acc.checked_mul(10)?.checked_add(u64::from(d - b'0'))
    });
    Some(match (value, negative) {
        (None, _) => u64::MAX,
        (Some(v), true) => v.wrapping_neg(),
        (Some(v), false) => v,
    })
}

fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn bye() -> ! {
    println!("Bye");
    let _ = std::io::stdout().flush();
    exit(0);
}

impl<R: BufRead> Bdb<R> {
    /// The instruction at `ip`, as the debugger prints it: the mnemonic, a
    /// space and, for an instruction with an operand, the operand. Past the
    /// program the reference shows its zeroed table, a `nop`.
    fn inst_text(&self) -> String {
        let inst = self.vm.program().get(self.vm.ip() as usize);
        let def = inst
            .and_then(|i| Op::from_u32(i.op))
            .map_or(&INST_DEFS[Op::Nop as usize], |op| op.def());
        match (inst, def.operand) {
            (Some(i), Some(_)) => format!("{} {}", def.name, i.operand),
            _ => format!("{} ", def.name),
        }
    }

    fn op_at_ip(&self) -> Option<Op> {
        self.vm
            .program()
            .get(self.vm.ip() as usize)
            .and_then(|i| Op::from_u32(i.op))
    }

    fn load_program(&mut self) {
        let loaded = Program::read_file(&self.program_path).unwrap_or_else(|e| {
            eprintln!("{}", e.display(&self.program_path.to_string_lossy()));
            exit(1);
        });
        self.vm.load(&loaded).unwrap_or_else(|e| {
            eprintln!("ERROR: {e}");
            exit(1);
        });
        self.vm.set_halted(true);
        self.step_over = false;
        self.call_depth = 0;
        println!("TODO(#467): BDB does not load symbols from a symbol table");
        for b in &mut self.breakpoints {
            b.broken = false;
            if std::mem::take(&mut b.labeled) {
                eprintln!("WARNING: label `` got removed");
            }
        }
        for name in loaded.externals.iter().map(|n| n.as_bytes()) {
            let native: Native = match name {
                b"write" => natives::write_stdout,
                b"external" => natives::external,
                _ => {
                    eprintln!("TODO(#276): bdb does not support native function loading");
                    continue;
                }
            };
            self.vm.push_native(native).unwrap_or_else(|e| {
                eprintln!("ERROR: {e}");
                exit(1);
            });
        }
    }

    fn fault(&mut self, fault: bm::Fault) {
        eprintln!(
            "{} at {} (INSTR: {})",
            fault.name(),
            self.vm.ip(),
            self.inst_text()
        );
        self.vm.set_halted(true);
    }

    fn step_instruction(&mut self) {
        if self.vm.is_halted() {
            eprintln!("ERR : Program is not being run");
            return;
        }
        if let Err(fault) = self.vm.step() {
            self.fault(fault);
        }
    }

    /// Runs until a breakpoint, a halt or a fault; in step-over mode, until
    /// the call that is being stepped over has returned.
    fn continue_program(&mut self) {
        if self.vm.is_halted() {
            eprintln!("ERR : Program is not being run");
            return;
        }
        loop {
            if self.step_over {
                match self.op_at_ip() {
                    Some(Op::Call) => self.call_depth = self.call_depth.wrapping_add(1),
                    Some(Op::Ret) => self.call_depth = self.call_depth.wrapping_sub(1),
                    _ => {}
                }
            }
            let ip = self.vm.ip();
            if let Some(bp) = self.breakpoints.iter_mut().find(|b| b.addr == ip) {
                if !bp.broken {
                    let label = if bp.labeled { " label ''" } else { "" };
                    println!("Hit breakpoint at {ip}{label}");
                    bp.broken = true;
                    self.call_depth = 0;
                    self.step_over = false;
                    return;
                }
                bp.broken = false;
            }
            if let Err(fault) = self.vm.step() {
                self.fault(fault);
                return;
            }
            if self.step_over && self.call_depth == 0 {
                return;
            }
            if self.vm.is_halted() {
                break;
            }
        }
        println!("Program halted.");
    }

    fn inspect_memory(&mut self, arguments: &[u8]) -> Outcome {
        let mut arguments = trim(arguments);
        let where_text = chop(&mut arguments, b' ');
        let count_text = arguments;
        let mut numbers = [0u64; 2];
        for (slot, text) in numbers.iter_mut().zip([where_text, count_text]) {
            match parse_word(text) {
                Some(n) => *slot = n,
                None => {
                    eprintln!(
                        "ERR : Cannot parse address, label or constant `{}`",
                        show(text)
                    );
                    return Outcome::Fail;
                }
            }
        }
        let [from, count] = numbers;
        let end = from.wrapping_add(count);
        let capacity = self.vm.memory().len() as u64;
        let (mut start, mut printed) = (from, 0u64);
        while start < end {
            let mut line = format!("{start:08X}:");
            let mut addr = start;
            // The three conditions are the reference's, in its order: the
            // count of printed bytes advances whenever it is tested.
            while addr < start.wrapping_add(16) {
                let within = printed < count;
                printed += 1;
                if !within || addr >= capacity {
                    break;
                }
                line.push_str(&format!(" {:02X}", self.vm.memory()[addr as usize]));
                addr += 1;
            }
            println!("{line}");
            start = start.wrapping_add(16);
        }
        Outcome::Ok
    }

    fn set_breakpoint(&mut self, arguments: &[u8]) {
        let text = trim(arguments);
        let Some(addr) = parse_word(text) else {
            eprintln!("ERR : `{}` is not a number", show(text));
            return;
        };
        if self.breakpoints.iter().any(|b| b.addr == addr) {
            eprintln!("ERR : Breakpoint already set");
        } else if self.breakpoints.len() >= BREAKPOINTS_CAPACITY {
            // The reference stops on an assertion here.
            eprintln!("ERR : Too many breakpoints (the limit is {BREAKPOINTS_CAPACITY})");
        } else {
            self.breakpoints.push(Breakpoint {
                addr,
                labeled: true,
                broken: false,
            });
            println!("INFO : Breakpoint set at {addr}");
        }
    }

    fn delete_breakpoint(&mut self, arguments: &[u8]) {
        let text = trim(arguments);
        // The reference reports a text that is not a number and then deletes
        // the breakpoint at address 0.
        let addr = parse_word(text).unwrap_or_else(|| {
            eprintln!("ERR : `{}` is not a number", show(text));
            0
        });
        match self.breakpoints.iter().position(|b| b.addr == addr) {
            // The reference aborts unless this is the first breakpoint.
            Some(i) => {
                self.breakpoints.remove(i);
                println!("INFO : Deleted breakpoint at {addr}");
            }
            None => eprintln!("ERR : No such breakpoint"),
        }
    }

    /// `r`: asks before restarting a program that is running or has halted.
    fn run_program(&mut self) {
        let halted = self.vm.is_halted();
        if !halted || self.op_at_ip() == Some(Op::Halt) {
            if halted {
                eprintln!("INFO : Program has halted.");
            } else {
                eprintln!("INFO : Program is already running.");
            }
            loop {
                print!("     : Restart the program? [y|N] ");
                let _ = std::io::stdout().flush();
                match self.input.getchar() {
                    Some(b'y' | b'Y') => {
                        self.input.getchar();
                        self.load_program();
                        break;
                    }
                    Some(b'n' | b'N') => {
                        self.input.getchar();
                        return;
                    }
                    Some(b'\n') => return,
                    None => bye(),
                    Some(_) => {}
                }
            }
        }
        self.vm.set_halted(false);
        self.continue_program();
    }

    fn command(&mut self, word: &[u8], arguments: &[u8]) -> Outcome {
        match word[0] {
            b's' => {
                self.step_instruction();
                println!("-> {}", self.inst_text());
            }
            b'n' => {
                self.step_over = true;
                self.call_depth = 0;
                self.continue_program();
                self.step_over = false;
                println!("-> {}", self.inst_text());
            }
            b'x' => return self.inspect_memory(arguments),
            b'p' => {
                let mut out = Vec::new();
                let _ = dump_stack(&mut out, self.vm.stack());
                let _ = std::io::stdout().write_all(&out);
            }
            b'w' => println!("ip = {}\nWARN : No location info available", self.vm.ip()),
            b'b' => self.set_breakpoint(arguments),
            b'd' => self.delete_breakpoint(arguments),
            b'r' => self.run_program(),
            b'c' => self.continue_program(),
            b'q' => bye(),
            b'h' => print!(
                "r - run program\n\
                 n - step over instruction\n\
                 s - step instruction\n\
                 c - continue program execution\n\
                 p - print a stack dump\n\
                 w - print location info\n\
                 x - inspect the memory (x <addr> <#bytes>)\n\
                 b - set breakpoint at address or label\n\
                 d - destroy breakpoint at address or label\n\
                 q - quit\n"
            ),
            _ => eprintln!("?"),
        }
        Outcome::Ok
    }

    fn run(&mut self) -> ! {
        // The buffer of the last command that was remembered, as a C string.
        let mut previous: Vec<u8> = Vec::new();
        while !self.input.eof {
            print!("(bdb) ");
            let _ = std::io::stdout().flush();
            let Some(line) = self.input.fgets() else {
                bye();
            };
            let buffer = c_string(&line).to_vec();
            let (mut word, mut arguments) = split_command(&buffer);
            // An empty line repeats the previous command.
            if word.is_empty() && !previous.is_empty() {
                (word, arguments) = split_command(&previous);
            }
            if word.is_empty() {
                continue;
            }
            if self.command(&word, &arguments) == Outcome::Ok && buffer.first() != Some(&b'\n') {
                previous.clone_from(&buffer);
            }
        }
        bye();
    }
}

/// The command word of a line and the text after it.
fn split_command(line: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut rest = trim(line);
    let word = trim(chop(&mut rest, b' '));
    (word.to_vec(), rest.to_vec())
}

fn main() {
    cli_common::restore_sigpipe();
    let Some(program_path) = std::env::args_os().nth(1) else {
        eprintln!("usage: bdb <executable>");
        exit(1);
    };
    print!(
        "BDB - The birtual machine debugger.\n\
         Type 'h' and enter for a quick help\n"
    );
    let stdin = std::io::stdin();
    let mut bdb = Bdb {
        vm: Vm::new(),
        program_path,
        breakpoints: Vec::new(),
        step_over: false,
        call_depth: 0,
        input: Input {
            reader: stdin.lock(),
            eof: false,
        },
    };
    bdb.load_program();
    bdb.run();
}
