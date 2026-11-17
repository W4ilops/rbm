//! Literal handling against hand-derived expectations on the original bytes, with no
//! reference output involved: where a `;` is data and where it is a comment.

use std::path::Path;

use basm::{Assembler, Sources};

fn asm(text: &[u8]) -> Result<basm::Assembled, String> {
    let mut sources = Sources::new();
    let file = sources.add(Path::new("g.basm"), text.to_vec()).unwrap();
    Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .map_err(|e| String::from_utf8_lossy(&sources.render(&e)).into_owned())
}

fn memory(text: &[u8]) -> Vec<u8> {
    let mut t = text.to_vec();
    t.extend_from_slice(b"\n%entry main:\n push s\n halt\n");
    asm(&t).unwrap().program.memory
}

#[test]
fn semicolon_inside_a_string_is_data() {
    assert_eq!(memory(b"%const s = \"a;b\""), b"a;b");
    assert_eq!(memory(b"%const s = \";\""), b";");
    assert_eq!(memory(b"%const s = \"a;\" ; \"b;\""), b"a;");
    assert_eq!(memory(b"%const s = \"it's;\""), b"it's;");
}

#[test]
fn escaped_delimiters_and_backslashes() {
    assert_eq!(memory(br#"%const s = "\";""#), b"\";");
    assert_eq!(memory(br#"%const s = "a\\" ; "x""#), b"a\\");
    assert_eq!(memory(br#"%const s = "\\\";""#), b"\\\";");
    assert_eq!(memory(br#"%const s = "\\;" ; \""#), b"\\;");
    assert_eq!(memory(br#"%const s = "\x3b;""#), b";;");
}

#[test]
fn actual_0xfe_bytes() {
    assert_eq!(memory(b"%const s = \"\xfe;\xfe\""), b"\xfe;\xfe");
    assert_eq!(memory(b"%const s = \"\xfe\" ; \"\xfe;\""), b"\xfe");
    let e = asm(b"%entry main:\n push \xfe\n halt\n").unwrap_err();
    assert!(
        e.starts_with("g.basm:2: ERROR: Unknown token starts with"),
        "{e:?}"
    );
}

#[test]
fn char_literals() {
    let push = |text: &[u8]| {
        let mut t = b"%entry main:\n".to_vec();
        t.extend_from_slice(text);
        t.extend_from_slice(b"\n halt\n");
        asm(&t).unwrap().program.insts[0].operand
    };
    assert_eq!(push(b" push ';'"), u64::from(b';'));
    assert_eq!(push(b" push '\"' ; \"unbalanced"), u64::from(b'"'));
    assert_eq!(push(b" push '\\' ; comment"), u64::from(b'\\'));
    assert_eq!(push(b" push ';;' ; ';'"), u64::from(b';') * 257);
}

#[test]
fn comments_and_unterminated_literals() {
    assert_eq!(memory(b"%const s = \"ok\" ; \"never closed"), b"ok");
    let e = asm(b"%const s = \"abc ; x\n%entry main:\n halt\n").unwrap_err();
    assert_eq!(e, "g.basm:1: ERROR: Could not find closing \"\n");
    let e = asm(b"%const s = 'a ; x'\n%entry main:\n halt\n").unwrap();
    let _ = e;
    let e = asm(b"; \"x\n%const s = \"a;b\"\n%error \"line;3\"\n").unwrap_err();
    assert_eq!(e, "g.basm:3: ERROR: line;3\n");
}

#[test]
fn literal_cannot_open_inside_the_name() {
    // The first word of an instruction ends at a space, so a quote in it is
    // plain text and a `;` after it starts the comment.
    let e = asm(b"%entry main:\n push\"a;b\"\n halt\n").unwrap_err();
    assert_eq!(e, "g.basm:2: ERROR: unknown instruction `push\"a`\n");
    // A directive name ends at the first non-name byte, so a quote right
    // after it opens a literal.
    let a = asm(b"%error\"x;y\"\n").unwrap_err();
    assert_eq!(a, "g.basm:1: ERROR: x;y\n");
    let a = asm(b"%error\t\"x;y\"\n").unwrap_err();
    assert_eq!(a, "g.basm:1: ERROR: x;y\n");
}

#[test]
fn line_numbers_survive_protected_semicolons() {
    let e = asm(b"%const a = \"1;\"\n%const b = \";2\"\n\n%entry main:\n bogus\n").unwrap_err();
    assert_eq!(e, "g.basm:5: ERROR: unknown instruction `bogus`\n");
}
