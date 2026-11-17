use std::path::Path;

use basm::{Linizer, Sources, StatementKind as K};

fn parse(text: &str) -> (Sources, Result<basm::Block, String>) {
    let mut s = Sources::new();
    let id = s
        .add(Path::new("s.basm"), text.as_bytes().to_vec())
        .unwrap();
    let mut lines = Linizer::new(&s, id);
    let r = basm::parse_block(&s, &mut lines)
        .and_then(|b| basm::expect_no_lines(&mut lines).map(|()| b));
    let r = r.map_err(|e| String::from_utf8_lossy(&s.render(&e)).into_owned());
    (s, r)
}

fn err(text: &str) -> String {
    parse(text).1.unwrap_err()
}

fn dot(text: &str) -> String {
    let (s, r) = parse(text);
    let mut out = Vec::new();
    basm::write_dot(&mut out, &s, &r.unwrap()).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn instruction_operands_follow_the_table() {
    let (_, b) = parse("nop 123\npush 1\n");
    let b = b.unwrap();
    assert!(matches!(&b[0].kind, K::Emit { operand: None, .. }));
    assert!(matches!(
        &b[1].kind,
        K::Emit {
            operand: Some(_),
            ..
        }
    ));
    assert_eq!(
        err("push\n"),
        "s.basm:1: ERROR: Cannot parse empty expression\n"
    );
    assert_eq!(
        err("frob 1\n"),
        "s.basm:1: ERROR: unknown instruction `frob`\n"
    );
}

#[test]
fn entry_with_a_colon_is_an_entry_and_a_label() {
    let (_, b) = parse("%entry main:\n");
    let b = b.unwrap();
    assert!(matches!(b[0].kind, K::Entry(_)) && matches!(b[1].kind, K::Label(_)));
    assert_eq!(b[0].loc, b[1].loc);
    assert_eq!(
        err("%entry 1:\n"),
        "s.basm:1: ERROR: expected binding name for a label\n"
    );
}

#[test]
fn elif_nests_an_if_in_the_else_block() {
    let (_, b) = parse("%if 1\n%elif 2\n%else\nnop\n%end\n");
    let K::If { els, .. } = &b.unwrap()[0].kind else {
        panic!()
    };
    assert!(matches!(&els[..], [s] if matches!(s.kind, K::If { .. })));
}

#[test]
fn block_errors_point_at_the_opening_line() {
    assert_eq!(
        err("%if 1\nnop\n"),
        "s.basm:4: ERROR: expected `%end` or `%else` or `%elif` after `%if`\ns.basm:1: NOTE: %if is here\n"
    );
    assert_eq!(
        err("%if 1\n%scope\n%end\n%else\n%else\n"),
        "s.basm:5: ERROR: expected `%end` after `%else`\ns.basm:4: NOTE: %else is here\n"
    );
    assert_eq!(
        err("%for i from 0 to 1\nnop\n"),
        "s.basm:4: ERROR: expected `%end` directive at the end of the `%for` block\ns.basm:1: NOTE: the %for block starts here\n"
    );
    assert_eq!(
        err("nop\n%end\n"),
        "s.basm:2: ERROR: unexpected directive line\n"
    );
    assert_eq!(
        err("%else\n"),
        "s.basm:1: ERROR: unexpected directive line\n"
    );
}

#[test]
fn directive_errors() {
    assert_eq!(
        err("%bogus\n"),
        "s.basm:1: ERROR: unknown directive `bogus`\n"
    );
    assert_eq!(err("% m(1)\n"), "s.basm:1: ERROR: unknown directive ``\n");
    assert_eq!(
        err("%const 1 = 2\n"),
        "s.basm:1: ERROR: expected binding name for %const binding\n"
    );
    assert_eq!(
        err("%const x 2\n"),
        "s.basm:1: ERROR: expected token `=`, but got `number`\n"
    );
    assert_eq!(
        err("%native a b\n"),
        "s.basm:1: ERROR: unexpected token `b`\n"
    );
    // Missing ": " and missing newline, as the reference prints them.
    assert_eq!(
        err("%include 5\n"),
        "s.basm:1ERROR: expected string literal as path for %include directive\n"
    );
    assert_eq!(
        err("%func f(a) a\n"),
        "s.basm:1: ERROR: expected either `if` or `=`"
    );
    assert_eq!(
        err("%for i 0 to 1\n"),
        "s.basm:1: ERROR: expected token `from`, but got `number`\n"
    );
}

#[test]
fn func_keeps_params_guard_and_ignores_trailing_tokens() {
    let (_, b) = parse("%func f(a, b) if a > b = a b\n");
    let K::Func { params, guard, .. } = &b.unwrap()[0].kind else {
        panic!()
    };
    assert_eq!(params.len(), 2);
    assert!(guard.is_some());
}

#[test]
fn macro_call_and_definition() {
    let (_, b) = parse("%macro m(a)\n%m(a)\n%end\n%m(1, 2)\n");
    let b = b.unwrap();
    assert!(
        matches!(&b[0].kind, K::MacroDef { params, body, .. } if params.len() == 1 && body.len() == 1)
    );
    assert!(matches!(&b[1].kind, K::MacroCall { args, .. } if args.len() == 2));
}

#[test]
fn dot_shapes() {
    assert_eq!(
        dot("%const x = 1\nl:\npush x\n"),
        "digraph AST {\nExpr_0 [shape=box label=\"Block\"]\nExpr_1 [shape=diamond label=\"%const x\"]\nExpr_2 [shape=circle label=\"1\"]\nExpr_1 -> Expr_2 [style=dotted]\nExpr_0 -> Expr_1\nExpr_3 [shape=diamond label=\"Label: l\"]\nExpr_1 -> Expr_3\nExpr_4 [shape=box label=\"push\"]\nExpr_5 [shape=box label=\"x\"]\nExpr_4 -> Expr_5 [style=dotted]\nExpr_3 -> Expr_4\n}\n"
    );
    // An absent else still prints an empty block.
    assert_eq!(dot("%if 1\n%end\n").matches("label=\"Block\"").count(), 3);
    // The reference writes %func parameter nodes without a newline.
    assert!(dot("%func f(a) = 1\n").contains("label=\"a\"]Expr_"));
}
