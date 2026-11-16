//! Checks the instruction table, type lattice and conversions against text
//! dumped from the reference C code (`tools/difftest/fixtures/gen_fixtures.sh`).

use bm::types::dump_type_hierarchy_as_dot;
use bm::{Fault, INST_DEFS, Op, Repr, Type, Word};

const REFERENCE: &str = include_str!("fixtures/reference.txt");
const REFERENCE_DOT: &str = include_str!("fixtures/type_hierarchy.dot");

fn lines(kind: &str) -> impl Iterator<Item = Vec<&'static str>> {
    REFERENCE.lines().filter_map(move |l| {
        let mut parts = l.split(' ');
        (parts.next() == Some(kind)).then(|| parts.collect())
    })
}

fn ty(name: &str) -> Type {
    Type::from_name(name).unwrap_or_else(|| panic!("unknown type {name}"))
}

fn types(list: &str) -> Vec<Type> {
    if list == "-" {
        Vec::new()
    } else {
        list.split(',').map(ty).collect()
    }
}

fn repr(name: &str) -> Repr {
    match name {
        "any" => Repr::Any,
        "u64" => Repr::U64,
        "i64" => Repr::I64,
        "f64" => Repr::F64,
        _ => panic!("unknown repr {name}"),
    }
}

#[test]
fn instruction_table_matches_reference() {
    let rows: Vec<_> = lines("inst").collect();
    assert_eq!(rows.len(), INST_DEFS.len());
    for row in rows {
        let n: usize = row[0].parse().unwrap();
        let op = Op::from_u32(n as u32).unwrap();
        assert_eq!(op as usize, n);
        let def = op.def();
        assert_eq!(def.name, row[1], "opcode {n}");
        let operand = (row[2] != "-").then(|| ty(row[2]));
        assert_eq!(def.operand, operand, "{}", def.name);
        assert_eq!(def.input, types(row[3]), "{}", def.name);
        assert_eq!(def.output, types(row[4]), "{}", def.name);
        assert_eq!(Op::from_name(row[1]), Some(op));
    }
}

#[test]
fn opcodes_outside_the_table_are_rejected() {
    assert_eq!(Op::from_u32(63), Some(Op::F2U));
    assert_eq!(Op::from_u32(64), None);
    assert_eq!(Op::from_u32(u32::MAX), None);
    assert_eq!(Op::from_name("PUSH"), None);
    assert_eq!(Op::from_name(""), None);
}

#[test]
fn type_lattice_matches_reference() {
    let rows: Vec<_> = lines("type").collect();
    assert_eq!(rows.len(), Type::ALL.len());
    for row in rows {
        let t = Type::ALL[row[0].parse::<usize>().unwrap()];
        assert_eq!(t.name(), row[1]);
        assert_eq!(t.supertype(), ty(row[2]), "{}", row[1]);
        assert_eq!(t.repr(), repr(row[3]), "{}", row[1]);
    }
    let subtype_rows: Vec<_> = lines("subtype").collect();
    assert_eq!(subtype_rows.len(), 81);
    for row in subtype_rows {
        assert_eq!(
            ty(row[0]).is_subtype_of(ty(row[1])),
            row[2] == "1",
            "{row:?}"
        );
    }
}

#[test]
fn type_names_are_exact() {
    assert_eq!(Type::from_name("Unsigned_Int"), Some(Type::UnsignedInt));
    assert_eq!(Type::from_name("unsigned_int"), None);
    assert_eq!(Type::from_name("UnsignedInt"), None);
}

#[test]
fn fault_names_match_reference() {
    let rows: Vec<_> = lines("err").collect();
    assert_eq!(rows.len(), 9);
    assert_eq!(rows[0], ["0", "ERR_OK"]);
    for row in &rows[1..] {
        let code: u32 = row[0].parse().unwrap();
        let fault = Fault::from_code(code).unwrap();
        assert_eq!(fault.code(), code);
        assert_eq!(fault.name(), row[1]);
        assert_eq!(fault.to_string(), row[1]);
    }
    assert_eq!(Fault::from_code(0), None);
    // Codes above the reference's 8 are additions; existing numbers are fixed.
    for (code, name) in [
        (9, "ERR_ARITHMETIC_OVERFLOW"),
        (10, "ERR_INVALID_SHIFT"),
        (11, "ERR_UNKNOWN_NATIVE_ERROR"),
    ] {
        let fault = Fault::from_code(code).unwrap();
        assert_eq!((fault.code(), fault.name()), (code, name));
    }
    assert_eq!(Fault::from_code(12), None);
}

#[test]
fn conversions_match_reference() {
    let rows: Vec<_> = lines("conv").collect();
    // 4 (from any) + 24 (u64) + 24 (i64) + 29 (f64: 5 samples x 4 targets, 3 negatives x 3 targets).
    assert_eq!(rows.len(), 81);
    for row in rows {
        let (from, to) = (repr(row[0]), repr(row[1]));
        let input = Word::from_u64(u64::from_str_radix(row[2], 16).unwrap());
        let expected = u64::from_str_radix(row[3], 16).unwrap();
        assert_eq!(input.convert(from, to).as_u64(), expected, "{row:?}");
    }
}

#[test]
fn float_to_integer_saturates() {
    let conv = |f: f64, to| Word::from_f64(f).convert(Repr::F64, to);
    assert_eq!(conv(f64::NAN, Repr::I64).as_i64(), 0);
    assert_eq!(conv(f64::INFINITY, Repr::I64).as_i64(), i64::MAX);
    assert_eq!(conv(f64::NEG_INFINITY, Repr::I64).as_i64(), i64::MIN);
    assert_eq!(conv(1e300, Repr::I64).as_i64(), i64::MAX);
    assert_eq!(conv(-1e300, Repr::I64).as_i64(), i64::MIN);
    assert_eq!(conv(-0.9, Repr::I64).as_i64(), 0);
    assert_eq!(conv(f64::NAN, Repr::U64).as_u64(), 0);
    assert_eq!(conv(-1.0, Repr::U64).as_u64(), 0);
    assert_eq!(conv(1e300, Repr::U64).as_u64(), u64::MAX);
}

#[test]
fn word_views_share_bits() {
    let w = Word::from_i64(-1);
    assert_eq!(w.as_u64(), u64::MAX);
    assert!(Word::from_f64(f64::NAN).as_f64().is_nan());
    assert_eq!(Word::from_f64(-0.0).as_u64(), 1 << 63);
    assert_eq!(size_of::<Word>(), 8);
    assert_eq!(align_of::<Word>(), 8);
}

#[test]
fn type_hierarchy_dot_matches_reference() {
    let mut out = Vec::new();
    dump_type_hierarchy_as_dot(&mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), REFERENCE_DOT);
}
