use std::path::Path;

use basm::{ErrorKind, Line, LineKind, Linizer, Loc, Sources, Span, TokenKind, Tokenizer};

fn sources(text: &[u8]) -> (Sources, basm::FileId) {
    let mut s = Sources::new();
    let id = s.add(Path::new("t.basm"), text.to_vec()).unwrap();
    (s, id)
}

fn lines(text: &[u8]) -> Vec<(u32, LineKind, String, String)> {
    let (s, id) = sources(text);
    let text = s.text(id);
    Linizer::new(&s, id)
        .map(|l: Line| {
            (
                l.loc.line,
                l.kind,
                String::from_utf8_lossy(l.name.of(text)).into_owned(),
                String::from_utf8_lossy(l.rest.of(text)).into_owned(),
            )
        })
        .collect()
}

fn tokens(text: &[u8]) -> Result<Vec<(TokenKind, String)>, String> {
    let (s, id) = sources(text);
    let loc = Loc { file: id, line: 7 };
    let mut t = Tokenizer::new(
        &s,
        loc,
        Span {
            start: 0,
            end: text.len() as u32,
        },
    );
    let mut out = Vec::new();
    loop {
        match t.advance() {
            Ok(Some(tok)) => {
                out.push((tok.kind, String::from_utf8_lossy(t.text(tok)).into_owned()))
            }
            Ok(None) => return Ok(out),
            Err(e) => return Err(String::from_utf8(s.render(&e)).unwrap()),
        }
    }
}

use LineKind::*;

#[test]
fn empty_and_blank_sources_have_no_lines() {
    for text in [&b""[..], b"\n", b"  \t\r\n\n", b"; c\n;d", b"\x0b\x0c"] {
        assert!(lines(text).is_empty(), "{text:?}");
    }
}

#[test]
fn blank_lines_are_counted() {
    let got = lines(b"\n\n; c\n  \npush 1\n\nx:\n");
    assert_eq!(got.iter().map(|l| l.0).collect::<Vec<_>>(), [5, 7]);
}

#[test]
fn missing_final_newline_and_crlf() {
    assert_eq!(lines(b"push 1"), lines(b"push 1\n"));
    assert_eq!(lines(b"push 1\r\nx:\r\n"), lines(b"push 1\nx:\n"));
    assert_eq!(lines(b"push 1\r\nx:").len(), 2);
}

#[test]
fn line_forms() {
    assert_eq!(
        lines(b"  push   1 2  "),
        [(1, Instruction, "push".into(), "1 2".into())]
    );
    assert_eq!(lines(b"nop"), [(1, Instruction, "nop".into(), "".into())]);
    assert_eq!(lines(b"loop :"), [(1, Label, "loop".into(), "".into())]);
    assert_eq!(
        lines(b"%const x = 1"),
        [(1, Directive, "const".into(), "x = 1".into())]
    );
}

#[test]
fn tab_is_not_an_instruction_separator() {
    assert_eq!(
        lines(b"push\t1"),
        [(1, Instruction, "push\t1".into(), "".into())]
    );
}

#[test]
fn directive_and_label_quirks() {
    assert_eq!(lines(b"% if x"), [(1, Directive, "".into(), "if x".into())]);
    assert_eq!(
        lines(b"%if(a)"),
        [(1, Directive, "if".into(), "(a)".into())]
    );
    assert_eq!(lines(b"a:b:"), [(1, Label, "a".into(), "".into())]);
    assert_eq!(lines(b"%foo:"), [(1, Directive, "foo".into(), ":".into())]);
}

#[test]
fn semicolon_inside_a_closed_literal_is_not_a_comment() {
    let rest = |t: &str| lines(t.as_bytes())[0].3.clone();
    assert_eq!(rest("%const s = \"a;b\""), "s = \"a;b\"");
    assert_eq!(rest("push ';'"), "';'");
    assert_eq!(rest("push \"a;b\" ; \"c;d\""), "\"a;b\"");
    assert_eq!(rest("push \"\" ; x"), "\"\"");
    assert_eq!(rest("push '\"' ; \"x"), "'\"'");
    assert_eq!(rest("push \"it's;\" 'x;'"), "\"it's;\" 'x;'");
    assert_eq!(rest("push \"a\\\";b\" ; c"), "\"a\\\";b\"");
    // A backslash inside a character literal is just a character.
    assert_eq!(rest("push '\\' ; c"), "'\\'");
}

#[test]
fn semicolon_outside_a_literal_starts_a_comment() {
    let rest = |t: &str| lines(t.as_bytes())[0].3.clone();
    assert_eq!(rest("push 1;2"), "1");
    assert_eq!(rest("push \"a\";b"), "\"a\"");
    // A quote with no partner is plain text, so the comment still starts.
    assert_eq!(rest("push \"abc ; def"), "\"abc");
    assert_eq!(rest("push 'abc ; def"), "'abc");
    assert_eq!(rest("push \"a\\\" ; x"), "\"a\\\"");
    assert_eq!(lines(b"; \"x\nlabel: ; 'y'\n").len(), 1);
    assert_eq!(
        tokens(b"s = \"a").unwrap_err(),
        "t.basm:7: ERROR: Could not find closing \"\n"
    );
}

#[test]
fn vertical_tab_and_form_feed_are_whitespace() {
    assert_eq!(
        lines(b"\x0b push 1\x0c"),
        [(1, Instruction, "push".into(), "1".into())]
    );
}

#[test]
fn spans_are_byte_offsets_of_the_source() {
    let text = "é\nlbl:\n  push é".as_bytes();
    let (s, id) = sources(text);
    let all: Vec<Line> = Linizer::new(&s, id).collect();
    assert_eq!(all[1].name, Span { start: 3, end: 6 });
    assert_eq!(all[2].rest, Span { start: 15, end: 17 });
}

#[test]
fn peek_does_not_consume() {
    let (s, id) = sources(b"a\nb\n");
    let mut l = Linizer::new(&s, id);
    let first = l.peek();
    assert_eq!(l.peek(), first);
    assert_eq!(l.next(), first);
    assert_eq!(l.next().unwrap().loc.line, 2);
    assert_eq!((l.peek(), l.next()), (None, None));
}

#[test]
fn token_kinds_and_numbers() {
    use TokenKind::*;
    let got = tokens(b"to from if proc toast 1e-5 0x1F 1.5.2 a==b = =").unwrap();
    let kinds: Vec<_> = got.iter().map(|t| t.0).collect();
    assert_eq!(
        kinds,
        [
            To, From, If, Proc, Name, Number, Minus, Number, Number, Number, Name, EqEq, Name, Eq,
            Eq
        ]
    );
    assert_eq!(got[5].1, "1e");
    assert_eq!(got[9].1, "1.5.2");
    assert_eq!(tokens(b"( ) { } , + - * / % > < ; ===").unwrap().len(), 15);
}

#[test]
fn string_and_char_tokens_keep_their_text_unescaped() {
    let got = tokens(br#""a\n" 'ab' "" 'x;'"#).unwrap();
    let text: Vec<_> = got.iter().map(|t| t.1.as_str()).collect();
    assert_eq!(text, [r"a\n", "ab", "", "x;"]);
}

#[test]
fn lexical_errors_name_the_line() {
    for (src, msg) in [
        (&b"\"abc"[..], "Could not find closing \""),
        (b"'a", "Could not find closing '"),
        (b"a @", "Unknown token starts with @"),
        (b"_x", "Unknown token starts with _"),
        (b".5", "Unknown token starts with ."),
    ] {
        assert_eq!(
            tokens(src).unwrap_err(),
            format!("t.basm:7: ERROR: {msg}\n"),
            "{src:?}"
        );
    }
}

#[test]
fn failed_scan_repeats_the_same_error() {
    let (s, id) = sources(b"a \"b");
    let mut t = Tokenizer::new(&s, Loc { file: id, line: 1 }, Span { start: 0, end: 4 });
    assert!(t.advance().unwrap().is_some());
    let first = t.peek().unwrap_err();
    assert_eq!(t.peek().unwrap_err(), first);
    assert_eq!(first.kind, ErrorKind::UnclosedQuote(b'"'));
}

#[test]
fn non_ascii_bytes_are_not_names_and_are_echoed_raw() {
    let (s, id) = sources("é".as_bytes());
    let mut t = Tokenizer::new(&s, Loc { file: id, line: 2 }, Span { start: 0, end: 2 });
    let e = t.advance().unwrap_err();
    assert_eq!(
        s.render(&e),
        b"t.basm:2: ERROR: Unknown token starts with \xc3\n"
    );
}

#[test]
fn expectations() {
    let (s, id) = sources(b"a )");
    let mut t = Tokenizer::new(&s, Loc { file: id, line: 3 }, Span { start: 0, end: 3 });
    assert_eq!(t.expect(TokenKind::Name).unwrap().kind, TokenKind::Name);
    let e = t.expect(TokenKind::Number).unwrap_err();
    assert_eq!(
        s.render(&e),
        b"t.basm:3: ERROR: expected token `number`, but got `)`\n"
    );
    let e = t.expect(TokenKind::Name).unwrap_err();
    assert_eq!(s.render(&e), b"t.basm:3: ERROR: expected token `name`\n");
    let (s, id) = sources(b"a");
    let mut t = Tokenizer::new(&s, Loc { file: id, line: 3 }, Span { start: 0, end: 1 });
    let e = t.expect_no_tokens().unwrap_err();
    assert_eq!(s.render(&e), b"t.basm:3: ERROR: unexpected token `a`\n");
    assert!(t.expect_no_tokens().is_ok());
}

fn parse_text(text: &[u8]) -> Result<basm::Expr, String> {
    let (s, id) = sources(text);
    let loc = Loc { file: id, line: 0 };
    basm::parse_all(
        &s,
        loc,
        Span {
            start: 0,
            end: text.len() as u32,
        },
    )
    .map_err(|e| String::from_utf8(s.render(&e)).unwrap())
}

#[test]
fn the_deepest_accepted_expression_fits_a_default_test_thread_stack() {
    let nest = basm::MAX_NESTING as usize;
    for (open, close) in [("(", ")"), ("f(", ")")] {
        let ok = format!("{}1{}", open.repeat(nest), close.repeat(nest));
        drop(parse_text(ok.as_bytes()).unwrap());
        let deep = format!("{}1{}", open.repeat(nest + 1), close.repeat(nest + 1));
        assert_eq!(
            parse_text(deep.as_bytes()).unwrap_err(),
            "t.basm:0: ERROR: expression is nested too deeply\n"
        );
    }
    let max = basm::MAX_DEPTH as usize;
    let chain = format!("{}1", "1+".repeat(max));
    assert_eq!(
        parse_text(chain.as_bytes()).unwrap().depth(),
        basm::MAX_DEPTH
    );
    assert_eq!(
        parse_text(format!("1+{chain}").as_bytes()).unwrap_err(),
        "t.basm:0: ERROR: expression is nested too deeply\n"
    );
}
