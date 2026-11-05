//! Mutation fuzzing of the parsers and the machine: no input may make a
//! library entry point panic, hang or overflow the stack. Inputs are mutated
//! copies of the example programs (and of the `.bm` files they assemble to),
//! plus keyword soup. Case `i` of seed `s` is reproducible alone (`--seed S
//! --index I`). Stack overflow and abort end the process, so the case that did
//! it is the last "running" line when `RUST_LOG`-style tracing is wanted:
//! replay the printed worker/index pair.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use basm::{Assembler, Os, Sources};
use bm::{Bm, Program, Vm, natives};

use crate::fuzz::Args;
use crate::proc::Error;
use crate::vm::Rng;

const WORKERS: u64 = 8;
const STACK: usize = 2 * 1024 * 1024;
/// Inputs that got past the front end: bm files read, programs assembled,
/// programs compiled.
static ACCEPTED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

const SLOW: Duration = Duration::from_secs(5);

const WORDS: &[&str] = &[
    "%include",
    "%const",
    "%native",
    "%assert",
    "%entry",
    "%error",
    "%if",
    "%elif",
    "%else",
    "%end",
    "%scope",
    "%for",
    "%from",
    "%to",
    "%macro",
    "%func",
    "push",
    "pop",
    "call",
    "ret",
    "jmp",
    "jmp_if",
    "halt",
    "native",
    "write",
    "external",
    "len",
    "int32",
    "byte_array",
    "file",
    "main:",
    "\"std.hasm\"",
    "\"x\"",
    "0x",
    "1e308",
    "-",
    "(",
    ")",
    ",",
    "==",
    "<=",
    "+",
    "*",
    "/",
    "%",
    "0",
    "18446744073709551615",
    "9223372036854775808",
    "'ab'",
    "\\x",
    "\\",
    "\"",
    "proc",
    "var",
    "while",
    "if",
    "else",
    "return",
    "ptr",
    "i64",
    "u8",
    "bool",
    "void",
    "cast",
    "load",
    "store",
    "heap_base",
    "for",
    "{",
    "}",
    ";",
    ":",
    "=",
    "#",
    "true",
    "false",
    "&&",
    "||",
    "!=",
    ">=",
    "<",
];

struct Corpus {
    basm: Vec<Vec<u8>>,
    bang: Vec<Vec<u8>>,
    bm: Vec<Vec<u8>>,
    include: PathBuf,
}

fn read_dir(dir: &Path, ext: &str) -> Result<Vec<Vec<u8>>, Error> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    paths.retain(|p| p.extension().is_some_and(|e| e == ext));
    paths.sort();
    paths
        .iter()
        .map(|p| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()).into()))
        .collect()
}

fn assemble(text: &[u8], include: &Path) -> Option<Program> {
    let mut sources = Sources::new();
    let file = sources.add(Path::new("fuzz.basm"), text.to_vec()).ok()?;
    Assembler::new(&mut sources, vec![include.to_owned()])
        .assemble(file)
        .ok()
        .map(|a| a.program)
}

fn corpus(root: &Path) -> Result<Corpus, Error> {
    let include = root.join("crates/basm/lib");
    let mut basm = read_dir(&root.join("examples/basm"), "basm")?;
    basm.extend(read_dir(&include, "hasm")?);
    let bang = read_dir(&root.join("examples/bang"), "bang")?;
    let mut bm = Vec::new();
    for text in &basm {
        if let Some(p) = assemble(text, &include) {
            let mut bytes = Vec::new();
            p.write(&mut bytes).map_err(|e| e.to_string())?;
            bm.push(bytes);
        }
    }
    for text in &bang {
        let compiled = ::bang::parse(text)
            .ok()
            .and_then(|m| ::bang::compile(&m, ::bang::Options::default()).ok());
        if let Some(out) = compiled {
            let mut bytes = Vec::new();
            out.program.write(&mut bytes).map_err(|e| e.to_string())?;
            bm.push(bytes);
        }
    }
    Ok(Corpus {
        basm,
        bang,
        bm,
        include,
    })
}

fn mutate(r: &mut Rng, input: &[u8], others: &[Vec<u8>], binary: bool) -> Vec<u8> {
    let mut v = input.to_vec();
    for _ in 0..1 + r.below(4) {
        match r.below(8) {
            0 if !v.is_empty() => {
                let i = r.below(v.len());
                v[i] ^= 1 << r.below(8);
            }
            1 if !v.is_empty() => {
                let i = r.below(v.len());
                v[i] = r.below(256) as u8;
            }
            2 if !v.is_empty() => {
                let i = r.below(v.len());
                v.remove(i);
            }
            3 => {
                let i = r.below(v.len() + 1);
                let b = if binary {
                    r.below(256) as u8
                } else {
                    r.pick(b" \n\"%,()-+*/;:{}'\\#0x1".as_slice())
                };
                v.insert(i, b);
            }
            4 if !binary => {
                let i = r.below(v.len() + 1);
                let w = r.pick(WORDS);
                v.splice(i..i, format!(" {w} ").bytes());
            }
            5 if !v.is_empty() => {
                let n = r.below(v.len() + 1);
                v.truncate(n);
            }
            6 if !v.is_empty() => {
                let a = r.below(v.len());
                let b = (a + 1 + r.below(64)).min(v.len());
                let chunk = v[a..b].to_vec();
                let at = r.below(v.len() + 1);
                v.splice(at..at, chunk);
            }
            _ => {
                let o = &others[r.below(others.len())];
                if !o.is_empty() {
                    let a = r.below(o.len());
                    let b = (a + 1 + r.below(128)).min(o.len());
                    let at = r.below(v.len() + 1);
                    v.splice(at..at, o[a..b].iter().copied());
                }
            }
        }
    }
    v
}

unsafe extern "C" fn discard(vm: *mut Bm) -> u32 {
    // SAFETY: the machine passes itself, valid and exclusive.
    unsafe { natives::write_to(vm, |_| {}) }
}

/// Runs a loaded program for a bounded number of steps.
fn execute(program: &Program) {
    let mut vm = Vm::new();
    if vm.load(program).is_err() {
        return;
    }
    for name in program.externals.iter().map(|n| n.as_bytes()) {
        let native: bm::Native = match name {
            b"write" => discard,
            b"external" => natives::external,
            _ => return,
        };
        if vm.push_native(native).is_err() {
            return;
        }
    }
    let _ = vm.run(5_000);
}

fn target_bm(c: &Corpus, r: &mut Rng) {
    let pick = r.below(c.bm.len());
    let bytes = mutate(r, &c.bm[pick], &c.bm, true);
    if let Ok(p) = Program::read(&mut bytes.as_slice()) {
        ACCEPTED[0].fetch_add(1, Ordering::Relaxed);
        let _ = bm::disasm::disassemble(&p);
        execute(&p);
    }
}

fn target_basm(c: &Corpus, r: &mut Rng) {
    let pick = r.below(c.basm.len());
    let text = mutate(r, &c.basm[pick], &c.basm, false);
    let mut sources = Sources::new();
    let Ok(file) = sources.add(Path::new("fuzz.basm"), text) else {
        return;
    };
    let Ok(asm) = Assembler::new(&mut sources, vec![c.include.clone()]).assemble(file) else {
        return;
    };
    ACCEPTED[1].fetch_add(1, Ordering::Relaxed);
    let _ = basm::verify(&asm);
    for os in [Os::Linux, Os::FreeBsd, Os::Windows, Os::MacOs] {
        for checked in [false, true] {
            let _ = basm::nasm_with(&asm, &sources, os, checked);
        }
    }
    for checked in [false, true] {
        let _ = basm::gas_arm64_with(&asm, checked);
    }
    execute(&asm.program);
}

fn target_bang(c: &Corpus, r: &mut Rng) {
    let pick = r.below(c.bang.len());
    let text = mutate(r, &c.bang[pick], &c.bang, false);
    let compiled = ::bang::parse(&text)
        .ok()
        .and_then(|m| ::bang::compile(&m, ::bang::Options::default()).ok());
    if let Some(out) = compiled {
        ACCEPTED[2].fetch_add(1, Ordering::Relaxed);
        execute(&out.program);
    }
}

type Target = (&'static str, fn(&Corpus, &mut Rng));

const TARGETS: [Target; 3] = [
    ("bm", target_bm),
    ("basm", target_basm),
    ("bang", target_bang),
];

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn case(c: &Corpus, seed: u64, target: usize, index: u64) -> Result<Duration, String> {
    let mut r = Rng(splitmix(seed ^ splitmix(index) ^ (target as u64 + 1)) | 1);
    let start = Instant::now();
    catch_unwind(AssertUnwindSafe(|| TARGETS[target].1(c, &mut r))).map_err(|p| {
        let what = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default();
        format!(
            "PANIC in {}: case {index}, replay with --seed {seed:#x} --index {index}: {what}",
            TARGETS[target].0
        )
    })?;
    Ok(start.elapsed())
}

pub fn run(root: &Path, args: &Args) -> Result<bool, Error> {
    let corpus = Arc::new(corpus(root)?);
    eprintln!(
        "corpus: {} basm, {} bang, {} bm",
        corpus.basm.len(),
        corpus.bang.len(),
        corpus.bm.len()
    );
    let (from, to) = match args.index {
        Some(i) => (i, i + 1),
        None => (0, args.programs),
    };
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let slowest = Arc::new(Mutex::new(BTreeMap::<usize, (Duration, u64)>::new()));
    let done = Arc::new(AtomicU64::new(0));
    // Panics are reported by the case; the default hook would print each one.
    std::panic::set_hook(Box::new(|_| {}));
    let start = Instant::now();
    let mut handles = Vec::new();
    for w in 0..WORKERS {
        let (corpus, failures, slowest, done) = (
            corpus.clone(),
            failures.clone(),
            slowest.clone(),
            done.clone(),
        );
        let seed = args.seed;
        let h = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let mut i = from + w;
                while i < to {
                    for (t, target) in TARGETS.iter().enumerate() {
                        match case(&corpus, seed, t, i) {
                            Ok(d) => {
                                let mut s = slowest.lock().unwrap();
                                let e = s.entry(t).or_insert((Duration::ZERO, 0));
                                if d > e.0 {
                                    *e = (d, i);
                                }
                                if d > SLOW {
                                    failures
                                        .lock()
                                        .unwrap()
                                        .push(format!("SLOW {}: case {i} took {d:?}", target.0));
                                }
                            }
                            Err(m) => failures.lock().unwrap().push(m),
                        }
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                    i += WORKERS;
                }
            })
            .map_err(|e| e.to_string())?;
        handles.push(h);
    }
    for h in handles {
        h.join().map_err(|_| "a fuzz worker died".to_owned())?;
    }
    let _ = std::panic::take_hook();
    let failures = failures.lock().unwrap();
    for f in failures.iter().take(20) {
        println!("FAIL {f}");
    }
    let n = done.load(Ordering::Relaxed);
    println!(
        "robust: {n} cases x 3 targets (bm file, basm, bang) in {:.1?}, seed {:#x}: {} failures",
        start.elapsed(),
        args.seed,
        failures.len()
    );
    println!(
        "  accepted by the front end: {} bm files, {} basm programs, {} bang programs",
        ACCEPTED[0].load(Ordering::Relaxed),
        ACCEPTED[1].load(Ordering::Relaxed),
        ACCEPTED[2].load(Ordering::Relaxed)
    );
    for (t, (d, i)) in slowest.lock().unwrap().iter() {
        println!("  slowest {}: {d:?} (case {i})", TARGETS[*t].0);
    }
    Ok(failures.is_empty())
}
