//! Seeded random programs against the sanitized reference VM.
//!
//! Program `i` of seed `s` comes from its own generator state, so any program
//! can be replayed alone (`--seed S --index I`) whatever the batch size. The
//! generator emits raw instruction sequences, including ones that reach
//! undefined behaviour in the reference. To keep the comparison meaningful,
//! the Rust machine first executes the program step by step and checks every
//! instruction against [`deviation`]: a program that would execute an
//! instruction in undefined or deliberately different territory is cut just
//! before it (the step limit becomes the number of steps already done), and the
//! difference that applies is counted. The reference, built with ASan and UBSan,
//! then runs the cut program; a sanitizer report there means the
//! classification missed something and counts as a failure. Programs are
//! split over worker threads, each feeding one reference process.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use bm::Op;

use crate::check_upstream;
use crate::proc::{self, Bounded, Error};
use crate::vm::{Case, MEMORY_END, NATIVES, Rng, base_memory, build_driver, deviation, pool};

pub struct Args {
    pub programs: u64,
    pub seed: u64,
    pub index: Option<u64>,
}

impl Default for Args {
    fn default() -> Args {
        Args {
            programs: 1_000_000,
            seed: 0x5eed_0008,
            index: None,
        }
    }
}

const STEP_LIMIT: i32 = 300;
const SHARDS: u64 = 16;

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// A stack word or operand: boundary values, small numbers, addresses near
/// the start and the end of memory (the bytes every case hashes).
fn word(r: &mut Rng, pool: &[u64]) -> u64 {
    match r.below(4) {
        0 | 1 => r.pick(pool),
        2 => r.below(20) as u64,
        _ => [r.below(130) as u64, MEMORY_END - 130 + r.below(130) as u64][r.below(2)],
    }
}

fn operand_for(r: &mut Rng, op: u32, len: usize, depth: usize, pool: &[u64]) -> u64 {
    match Op::from_u32(op) {
        Some(Op::Jmp | Op::JmpIf | Op::Call) if r.below(10) != 0 => r.below(len + 1) as u64,
        Some(Op::Dup | Op::Swap) if r.below(10) != 0 => r.below(depth + 2) as u64,
        Some(Op::Native) => r.below(NATIVES as usize + 2) as u64,
        Some(Op::Push) => word(r, pool),
        _ => r.pick(pool),
    }
}

/// Program `index` of the run with `seed`.
fn generate(seed: u64, index: u64) -> Case {
    let mut r = Rng(splitmix(seed ^ splitmix(index)) | 1);
    let pool = pool();
    let len = 1 + r.below(24);
    let mut stack: Vec<u64> = (0..r.below(5)).map(|_| word(&mut r, &pool)).collect();
    let mut depth = stack.len();
    let mut insts = Vec::with_capacity(len + 1);
    for _ in 0..len {
        // Mostly instructions whose inputs the simulated stack can supply.
        let op = loop {
            let op = match r.below(400) {
                0 => 64,
                1 => 1000,
                _ => r.below(Op::ALL.len()) as u32,
            };
            let needs = Op::from_u32(op).map_or(0, |o| o.def().input.len());
            if needs <= depth || r.below(30) == 0 {
                break op;
            }
        };
        if let Some(o) = Op::from_u32(op) {
            let def = o.def();
            depth = depth.saturating_sub(def.input.len()) + def.output.len();
        }
        insts.push((op, operand_for(&mut r, op, len, depth, &pool)));
    }
    if r.below(10) != 0 {
        insts.push((Op::Halt as u32, 0));
    }
    stack.truncate(1024);
    Case {
        insts,
        stack,
        mem: base_memory(),
        limit: STEP_LIMIT,
    }
}

/// The case with its step limit cut before the first instruction in
/// undefined territory, and that instruction's difference.
fn cut_before_deviation(case: &Case) -> (Case, Option<&'static str>) {
    let mut vm = case.machine();
    let mut steps = 0;
    while steps < case.limit && !vm.is_halted() {
        let Some(&bm::RawInst { op, operand }) = vm.program().get(vm.ip() as usize) else {
            break;
        };
        let stack = vm.stack();
        let at = |back: usize| {
            stack
                .len()
                .checked_sub(back)
                .map_or(0, |i| stack[i].as_u64())
        };
        if let Some(d) = deviation(op, operand, stack.len() as u64, at(1), at(2)) {
            return (
                Case {
                    limit: steps,
                    ..case.clone()
                },
                Some(d),
            );
        }
        if vm.step().is_err() {
            break;
        }
        steps += 1;
    }
    (case.clone(), None)
}

enum Verdict {
    Agree,
    /// The reference printed `reference` where the Rust VM printed `rust`;
    /// an empty reference means the driver died (a sanitizer report).
    Differ {
        reference: String,
        rust: String,
    },
}

fn reference_lines(exe: &Path, cases: &[Case]) -> Result<(Vec<String>, String), Error> {
    let input: String = cases.iter().map(|c| c.line() + "\n").collect();
    let out = Command::new(exe).run_bounded(Some(input.into_bytes()), proc::BATCH)?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let diagnostics = if out.status.success() {
        String::new()
    } else {
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .take(6)
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok((stdout.lines().map(str::to_owned).collect(), diagnostics))
}

/// Compares one already-cut case; used by the minimizer.
fn check_one(exe: &Path, case: &Case) -> Result<Verdict, Error> {
    let (cut, _) = cut_before_deviation(case);
    let (lines, _) = reference_lines(exe, std::slice::from_ref(&cut))?;
    let rust = cut.run_rust();
    Ok(match lines.first() {
        Some(l) if *l == rust => Verdict::Agree,
        l => Verdict::Differ {
            reference: l.cloned().unwrap_or_default(),
            rust,
        },
    })
}

struct Shard {
    compared: u64,
    cut: BTreeMap<&'static str, u64>,
    outcomes: BTreeMap<String, u64>,
    /// Index of the first divergence and the reference's diagnostics.
    failure: Option<(u64, String)>,
}

fn run_shard(exe: &Path, seed: u64, range: std::ops::Range<u64>) -> Result<Shard, Error> {
    let mut shard = Shard {
        compared: 0,
        cut: BTreeMap::new(),
        outcomes: BTreeMap::new(),
        failure: None,
    };
    let cases: Vec<Case> = range
        .clone()
        .map(|i| {
            let (case, d) = cut_before_deviation(&generate(seed, i));
            if let Some(d) = d {
                *shard.cut.entry(d).or_default() += 1;
            }
            case
        })
        .collect();
    let (lines, diagnostics) = reference_lines(exe, &cases)?;
    for ((i, case), want) in range.clone().zip(&cases).zip(&lines) {
        shard.compared += 1;
        if case.run_rust() != *want {
            shard.failure = Some((i, String::new()));
            return Ok(shard);
        }
        let outcome = want.split(' ').next().unwrap_or("");
        *shard.outcomes.entry(outcome.to_owned()).or_default() += 1;
    }
    if lines.len() < cases.len() {
        let at = range.start + lines.len() as u64;
        shard.failure = Some((at, diagnostics));
    }
    Ok(shard)
}

/// Shrinks `case` while `fails` stays true: instructions become nops, stack
/// words are dropped or zeroed, operands zeroed, the limit lowered; trailing
/// nops are removed.
fn minimize(mut case: Case, mut fails: impl FnMut(&Case) -> bool) -> Case {
    let nop = (Op::Nop as u32, 0);
    loop {
        let before = (case.insts.clone(), case.stack.clone(), case.limit);
        for i in 0..case.insts.len() {
            for replacement in [nop, (case.insts[i].0, 0)] {
                let mut c = case.clone();
                c.insts[i] = replacement;
                if c.insts[i] != case.insts[i] && fails(&c) {
                    case = c;
                    break;
                }
            }
        }
        for i in (0..case.stack.len()).rev() {
            let mut c = case.clone();
            c.stack.remove(i);
            if fails(&c) {
                case = c;
            } else if case.stack[i] != 0 {
                c = case.clone();
                c.stack[i] = 0;
                if fails(&c) {
                    case = c;
                }
            }
        }
        for limit in 1..case.limit {
            let c = Case {
                limit,
                ..case.clone()
            };
            if fails(&c) {
                case = c;
                break;
            }
        }
        while case.insts.last() == Some(&nop) && case.insts.len() > 1 {
            let mut c = case.clone();
            c.insts.pop();
            if !fails(&c) {
                break;
            }
            case = c;
        }
        if before == (case.insts.clone(), case.stack.clone(), case.limit) {
            return case;
        }
    }
}

fn describe(case: &Case) -> String {
    let mut s = format!("stack {:x?}, step limit {}\n", case.stack, case.limit);
    for (i, &(op, operand)) in case.insts.iter().enumerate() {
        let name = Op::from_u32(op).map_or("<illegal>", |o| o.def().name);
        s += &format!("    {i:3}  {name} {operand:#x} (opcode {op})\n");
    }
    s
}

pub fn run(up: &Path, oracle: &Path, args: &Args) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let started = Instant::now();
    let dir = oracle.join("tmp-vm");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let exe = build_driver(up, &dir)?;
    let (start, end) = match args.index {
        Some(i) => (i, i + 1),
        None => (0, args.programs),
    };
    let per = (end - start).div_ceil(SHARDS).max(1);
    let ranges: Vec<_> = (0..SHARDS)
        .map(|k| (start + k * per).min(end)..(start + (k + 1) * per).min(end))
        .filter(|r| !r.is_empty())
        .collect();
    let shards: Vec<Result<Shard, Error>> = std::thread::scope(|s| {
        let work: Vec<_> = ranges
            .into_iter()
            .map(|r| {
                let exe = &exe;
                s.spawn(move || run_shard(exe, args.seed, r))
            })
            .collect();
        work.into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("worker panicked".into())))
            .collect()
    });
    let mut total = Shard {
        compared: 0,
        cut: BTreeMap::new(),
        outcomes: BTreeMap::new(),
        failure: None,
    };
    for shard in shards {
        let shard = shard?;
        total.compared += shard.compared;
        for (k, v) in shard.cut {
            *total.cut.entry(k).or_default() += v;
        }
        for (k, v) in shard.outcomes {
            *total.outcomes.entry(k).or_default() += v;
        }
        if let Some(f) = shard.failure {
            if total.failure.as_ref().is_none_or(|(i, _)| f.0 < *i) {
                total.failure = Some(f);
            }
        }
    }
    let mut ok = true;
    if let Some((index, diagnostics)) = &total.failure {
        ok = false;
        let case = generate(args.seed, *index);
        let min = minimize(case, |c| {
            matches!(check_one(&exe, c), Ok(Verdict::Differ { .. }) | Err(_))
        });
        println!(
            "FAIL program {index} of seed {:#x} (replay: difftest fuzz --seed {:#x} --index {index})\n{diagnostics}",
            args.seed, args.seed
        );
        println!("minimized:\n{}", describe(&min));
        if let Ok(Verdict::Differ { reference, rust }) = check_one(&exe, &min) {
            println!(
                "  reference: {}\n  rust:      {rust}",
                if reference.is_empty() {
                    "(no result: the reference process died)"
                } else {
                    &reference
                }
            );
        }
    }
    println!("outcomes: {:?}", total.outcomes);
    println!(
        "cut before undefined or changed behaviour, by difference: {:?}",
        total.cut
    );
    println!(
        "{} programs compared (seed {:#x}), {} failures, {:.1}s",
        total.compared,
        args.seed,
        u32::from(!ok),
        started.elapsed().as_secs_f64()
    );
    check_upstream(up, oracle)?;
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_replayable_alone() {
        let a = generate(7, 12345);
        let b = generate(7, 12345);
        assert_eq!((a.insts, a.stack), (b.insts, b.stack));
        assert_ne!(generate(7, 1).insts, generate(7, 2).insts);
        assert_ne!(generate(7, 1).insts, generate(8, 1).insts);
    }

    #[test]
    fn programs_stay_within_the_machine_limits() {
        for i in 0..2000 {
            let c = generate(1, i);
            assert!(c.insts.len() <= 25 && c.stack.len() <= 4);
        }
    }

    #[test]
    fn a_program_is_cut_before_its_undefined_instruction() {
        let c = Case {
            insts: vec![
                (Op::Push as u32, 1),
                (Op::Push as u32, 64),
                (Op::Shl as u32, 0),
                (Op::Halt as u32, 0),
            ],
            stack: vec![],
            mem: base_memory(),
            limit: 300,
        };
        let (cut, d) = cut_before_deviation(&c);
        assert_eq!((cut.limit, d), (2, Some("shift-count")));
        let (same, none) = cut_before_deviation(&Case {
            insts: vec![(Op::Nop as u32, 0)],
            ..c
        });
        assert_eq!((same.limit, none), (300, None));
    }

    #[test]
    fn the_minimizer_keeps_only_what_the_failure_needs() {
        let c = generate(3, 99);
        let needle = (Op::MultU as u32, 5);
        let mut big = c.clone();
        big.insts.insert(2.min(big.insts.len()), needle);
        big.stack = vec![9, 8, 7];
        let min = minimize(big, |c| c.insts.contains(&needle));
        assert_eq!(
            min.insts
                .iter()
                .filter(|i| **i != (Op::Nop as u32, 0))
                .count(),
            1
        );
        assert!(min.stack.is_empty());
        assert_eq!(min.limit, 1);
    }
}
