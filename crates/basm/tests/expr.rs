use std::path::Path;

use basm::{BinaryOp, Expr, Loc, Sources, Span};

fn parse(text: &[u8]) -> (Sources, Result<Expr, String>) {
    let mut s = Sources::new();
    let id = s.add(Path::new("e.basm"), text.to_vec()).unwrap();
    let r = basm::parse_all(
        &s,
        Loc { file: id, line: 4 },
        Span {
            start: 0,
            end: text.len() as u32,
        },
    );
    let r = r.map_err(|e| String::from_utf8_lossy(&s.render(&e)).into_owned());
    (s, r)
}

fn dump(text: &str) -> String {
    let (_, r) = parse(text.as_bytes());
    let mut out = Vec::new();
    r.unwrap().dump(&mut out, text.as_bytes(), 0).unwrap();
    String::from_utf8(out).unwrap()
}

fn err(text: &str) -> String {
    parse(text.as_bytes()).1.unwrap_err()
}

#[test]
fn precedence_and_associativity() {
    let (_, e) = parse(b"a + b * c - d");
    let Expr::Binary(top) = e.unwrap() else {
        panic!()
    };
    assert_eq!(top.op, BinaryOp::Minus);
    assert!(matches!(&top.left, Expr::Binary(l) if l.op == BinaryOp::Plus));
    assert_eq!(
        dump("a < b + c % d"),
        "Binary Op: <\n  Left:\n    Binding: a\n  Right:\n    Binary Op: +\n      Left:\n        Binding: b\n      Right:\n        Binary Op: %\n          Left:\n            Binding: c\n          Right:\n            Binding: d\n"
    );
    assert_eq!(dump("(a)"), "Binding: a\n");
    assert_eq!(dump("a-b-c").matches("Binary Op: -").count(), 2);
}

#[test]
fn integer_literals() {
    for (text, want) in [
        ("0", 0),
        ("007", 7),
        ("0xff", 255),
        ("0xFF", 255),
        ("18446744073709551615", u64::MAX),
        ("18446744073709551616", u64::MAX),
        ("0x10000000000000000", u64::MAX),
        ("-1", u64::MAX),
        ("- 1", u64::MAX),
        ("-0", 0),
    ] {
        assert_eq!(parse(text.as_bytes()).1.unwrap(), Expr::Int(want), "{text}");
    }
}

#[test]
fn float_literals() {
    for (text, want) in [
        ("1.5", 1.5),
        ("1.", 1.0),
        ("1e5", 1e5),
        ("1.e5", 1e5),
        ("-2.5", -2.5),
        ("0X1.8p1", 3.0),
        ("0X.8", 0.5),
        ("0X1F", 31.0),
        ("1e999", f64::INFINITY),
    ] {
        assert_eq!(
            parse(text.as_bytes()).1.unwrap(),
            Expr::Float(want),
            "{text}"
        );
    }
    let Expr::Float(z) = parse(b"-0.0").1.unwrap() else {
        panic!()
    };
    assert!(z.is_sign_negative());
    assert_eq!(dump("-0.0"), "Float Literal: -0.000000\n");
}

#[test]
fn malformed_numbers_report_once_and_stop() {
    for (text, msg) in [
        ("1e", "`1e` is not a number literal"),
        ("1.2.3", "`1.2.3` is not a number literal"),
        ("0b11", "`0b11` is not a number literal"),
        ("0X1p", "`0X1p` is not a number literal"),
        ("0x", "`0x` is not a hex literal"),
        ("0xg1", "`0xg1` is not a hex literal"),
        ("0x1.5", "`0x1.5` is not a hex literal"),
    ] {
        assert_eq!(err(text), format!("e.basm:4: ERROR: {msg}\n"), "{text}");
    }
    assert_eq!(
        err("1e + (2"),
        "e.basm:4: ERROR: `1e` is not a number literal\n"
    );
}

#[test]
fn char_and_string_literals() {
    let (_, e) = parse(b"'abc'");
    let Expr::Char(c) = e.unwrap() else { panic!() };
    assert_eq!((c.as_bytes(), c.value()), (&b"abc"[..], 0x61_62_63));
    assert_eq!(dump("'a;'"), "Char Literal: 'a;'\n");
    assert!(parse(b"'abcdefgh'").1.is_ok());
    assert!(
        err("'abcdefghi'").ends_with("less or equal to 8 to be able to fit into a 64 bit number\n")
    );
    let (_, e) = parse(br#""a\nb\x41\xfF\0""#);
    assert_eq!(e.unwrap(), Expr::Str(b"a\nbA\xff\0".to_vec().into()));
}

#[test]
fn string_escape_errors() {
    // `\"` is an escaped quote, so a trailing one leaves the string
    // open; a lone trailing backslash cannot occur in a closed string.
    assert_eq!(
        err(r#""a\""#),
        "e.basm:4: ERROR: Could not find closing \"\n"
    );
    let (_, e) = parse(br#""a\"b\\c""#);
    assert_eq!(e.unwrap(), Expr::Str(b"a\"b\\c".to_vec().into()));
    assert!(err(r#""\x4""#).contains("Expected format `\\xhh`"));
    assert_eq!(
        err(r#""\x4g""#),
        "e.basm:4: ERROR incorrect hexadecimal escape code\n"
    );
    // No newline: the reference ends this message without one.
    assert_eq!(
        err(r#""\t""#),
        "e.basm:4: ERROR: unknown escape character `t`"
    );
}

#[test]
fn output_stops_at_a_nul_byte_like_the_reference() {
    assert_eq!(dump(r#""a\0b""#), "String Literal: \"a\"\n");
}

#[test]
fn calls() {
    assert_eq!(
        dump("f(1, g())"),
        "Funcall: f\n  Arg:\n    Int Literal: 1\n  Arg:\n    Funcall: g\n"
    );
    let (_, e) = parse(b"f(1, \"x\")");
    let mut dot = Vec::new();
    e.unwrap().write_dot(&mut dot, b"f(1, \"x\")").unwrap();
    assert_eq!(
        String::from_utf8(dot).unwrap(),
        "digraph Expr {\nExpr_0 [shape=diamond label=\"f\"]\nExpr_1 [shape=box label=\"Args\"]\nExpr_2 [shape=circle label=\"1\"]\nExpr_1 -> Expr_2\nExpr_3 [shape=circle label=\"x\"]\nExpr_1 -> Expr_3\nExpr_0 -> Expr_1\n}\n"
    );
}

#[test]
fn syntax_errors() {
    for (text, msg) in [
        ("", "Cannot parse empty expression"),
        ("  ", "Cannot parse empty expression"),
        ("1 +", "Cannot parse empty expression"),
        ("+ 1", "expected primary expression but found plus"),
        ("1 * * 2", "expected primary expression but found multiply"),
        ("(", "Cannot parse empty expression"),
        ("(1", "expected token `)`"),
        ("1)", "unexpected token `)`"),
        ("1 2", "unexpected token `2`"),
        ("f(1", "expected ) or comma"),
        ("f(1 2)", "expected )"),
        ("f(,)", "expected primary expression but found comma"),
        ("f(1,)", "expected primary expression but found )"),
        ("-a", "expected token `number`, but got `name`"),
        ("-", "expected token `number`"),
        ("a = b", "unexpected token `=`"),
        ("a to b", "unexpected token `to`"),
        ("to", "expected primary expression but found to"),
        ("\"abc", "Could not find closing \""),
        ("@", "Unknown token starts with @"),
    ] {
        assert_eq!(err(text), format!("e.basm:4: ERROR: {msg}\n"), "{text:?}");
    }
}
