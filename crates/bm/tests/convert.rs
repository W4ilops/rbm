use bm::vm::float_to_u64;
use bm::{Arith, ArithError, Repr, Word};

fn f2u(x: f64) -> u64 {
    Word::from_f64(x).convert(Repr::F64, Repr::U64).as_u64()
}

#[test]
fn assembler_float_to_unsigned_saturates() {
    let two63 = 9_223_372_036_854_775_808.0_f64;
    let two64 = 18_446_744_073_709_551_616.0_f64;
    let below = |x: f64| f64::from_bits(x.to_bits() - 1);
    let above = |x: f64| f64::from_bits(x.to_bits() + 1);
    for (x, want) in [
        (0.0, 0),
        (-0.0, 0),
        (0.9, 0),
        (1.9, 1),
        (-0.5, 0),
        (-1.0, 0),
        (-2.5, 0),
        (f64::MIN, 0),
        (f64::NEG_INFINITY, 0),
        (f64::NAN, 0),
        (-f64::NAN, 0),
        (below(two63), (1 << 63) - 1024),
        (two63, 1 << 63),
        (above(two63), (1 << 63) + 2048),
        (below(two64), u64::MAX - 2047),
        (two64, u64::MAX),
        (above(two64), u64::MAX),
        (f64::MAX, u64::MAX),
        (f64::INFINITY, u64::MAX),
    ] {
        assert_eq!(f2u(x), want, "{x:e}");
    }
}

#[test]
fn assembler_conversion_differs_from_the_vm_rule_for_negatives() {
    // The VM's f2u wraps negative values through i64; the assembler's does not.
    assert_eq!(float_to_u64(-1.0), u64::MAX);
    assert_eq!(f2u(-1.0), 0);
}

/// The VM's `f2u` at and next to every boundary, with adjacent
/// representable values from the bit patterns. The expected numbers are
/// written out, not computed by a C cast, whose result is undefined there.
#[test]
fn vm_float_to_unsigned_semantics() {
    let two63 = 9_223_372_036_854_775_808.0_f64;
    let two64 = 18_446_744_073_709_551_616.0_f64;
    let below = |x: f64| f64::from_bits(x.to_bits() - 1);
    let above = |x: f64| f64::from_bits(x.to_bits() + 1);
    // On a negative value `below` (bits - 1) moves toward zero, `above` away.
    let i64_min = -two63;
    for (x, want) in [
        (f64::NAN, 0),
        (-f64::NAN, 0),
        (0.0, 0),
        (-0.0, 0),
        (above(0.0), 0),
        (0.9999999999999999, 0),
        (1.0, 1),
        (1.9, 1),
        (below(two63), (1 << 63) - 1024),
        (two63, 1 << 63),
        (above(two63), (1 << 63) + 2048),
        (below(two64), u64::MAX - 2047),
        (two64, u64::MAX),
        (above(two64), u64::MAX),
        (f64::MAX, u64::MAX),
        (f64::INFINITY, u64::MAX),
        // Negative values keep the conversion through i64.
        (-0.5, 0),
        (-1.0, u64::MAX),
        (below(-1.0), 0),
        (above(-1.0), u64::MAX),
        (below(i64_min), 0x8000_0000_0000_0400),
        (i64_min, 1 << 63),
        (above(i64_min), 1 << 63),
        (f64::MIN, 1 << 63),
        (f64::NEG_INFINITY, 1 << 63),
    ] {
        assert_eq!(float_to_u64(x), want, "{x:e} ({:#x})", x.to_bits());
    }
}

#[test]
fn vm_and_assembler_agree_on_nonnegative_values() {
    let two63 = 9_223_372_036_854_775_808.0_f64;
    let two64 = 18_446_744_073_709_551_616.0_f64;
    for x in [
        0.0,
        0.5,
        1.0,
        123456.789,
        f64::from_bits(two63.to_bits() - 1),
        two63,
        f64::from_bits(two63.to_bits() + 1),
        f64::from_bits(two64.to_bits() - 1),
        two64,
        f64::INFINITY,
        f64::NAN,
    ] {
        assert_eq!(float_to_u64(x), f2u(x), "{x:e}");
    }
}

#[test]
fn arithmetic_errors_replace_the_reference_crashes() {
    let w = Word::from_u64;
    assert_eq!(
        w(1).arith(Arith::Div, w(0), Repr::U64),
        Err(ArithError::DivByZero)
    );
    assert_eq!(
        w(1).arith(Arith::Mod, w(0), Repr::I64),
        Err(ArithError::DivByZero)
    );
    let min = Word::from_i64(i64::MIN);
    assert_eq!(
        min.arith(Arith::Div, Word::from_i64(-1), Repr::I64),
        Err(ArithError::Overflow)
    );
    assert_eq!(
        min.arith(Arith::Mod, Word::from_i64(-1), Repr::I64),
        Ok(w(0))
    );
    assert_eq!(
        w(1).arith(Arith::Plus, w(1), Repr::Any),
        Err(ArithError::Vague)
    );
    assert_eq!(w(u64::MAX).arith(Arith::Plus, w(2), Repr::U64), Ok(w(1)));
    let f = Word::from_f64;
    assert_eq!(
        f(1.0)
            .arith(Arith::Div, f(0.0), Repr::F64)
            .unwrap()
            .as_f64(),
        f64::INFINITY
    );
    assert_eq!(
        f(5.5)
            .arith(Arith::Mod, f(2.0), Repr::F64)
            .unwrap()
            .as_f64(),
        1.5
    );
    assert_eq!(
        f(-5.5)
            .arith(Arith::Mod, f(2.0), Repr::F64)
            .unwrap()
            .as_f64(),
        -1.5
    );
    assert_eq!(
        f(f64::NAN).arith(Arith::Eq, f(f64::NAN), Repr::F64),
        Ok(w(0))
    );
}
