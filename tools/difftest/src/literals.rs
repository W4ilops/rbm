//! The two deliberate differences in literal handling, recognized from the input alone so no
//! other disagreement can hide in them.
//!
//! * A `;` inside a closed literal stays in the literal (the reference starts
//!   a comment there). The reference is run on a twin of the file in which
//!   each such `;` is the byte 0xfe, which no corpus uses, and its output has
//!   0xfe turned back into `;`. The port must match that exactly.
//! * `\"` and `\\` inside a string are an escaped quote and backslash (the
//!   reference ends the string at the quote and rejects the backslash pair).
//!   These inputs are counted, and covered by the unit tests.

/// The file with every `;` inside a closed literal replaced by 0xfe, or
/// `None` when there is none.
pub(crate) fn twin(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = text.to_vec();
    let mut line_start = 0;
    while line_start < out.len() {
        let line_end = out[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(out.len(), |n| line_start + n);
        let mut i = line_start;
        while i < line_end && matches!(out[i], b' ' | b'\t'..=b'\r') {
            i += 1;
        }
        // Literals open only after the name; a `;` before that is a comment.
        let name_end = if out.get(i) == Some(&b'%') {
            (i + 1..line_end)
                .find(|&k| !(out[k].is_ascii_alphanumeric() || out[k] == b'_'))
                .unwrap_or(line_end)
        } else {
            (i..line_end).find(|&k| out[k] == b' ').unwrap_or(line_end)
        };
        if !out[i..name_end].contains(&b';') {
            i = name_end;
            while i < line_end {
                match out[i] {
                    b';' => break,
                    q @ (b'"' | b'\'') => {
                        let close = (i + 1..line_end).find(|&k| out[k] == q);
                        match close {
                            Some(c) => {
                                for b in &mut out[i + 1..c] {
                                    if *b == b';' {
                                        *b = 0xfe;
                                    }
                                }
                                i = c + 1;
                            }
                            None => i += 1,
                        }
                    }
                    _ => i += 1,
                }
            }
        }
        line_start = line_end + 1;
    }
    (out != text).then_some(out)
}

/// The reference's output for a twin, as it would read with the `;` back.
pub(crate) fn restore(output: &[u8]) -> Vec<u8> {
    output
        .iter()
        .map(|&b| if b == 0xfe { b';' } else { b })
        .collect()
}

/// Whether the input holds an escaped quote or backslash inside a string.
pub(crate) fn has_escape_pair(text: &[u8]) -> bool {
    text.windows(2).any(|w| w == b"\\\"" || w == b"\\\\")
}

/// Like `restore`, for output that prints non-printable bytes as `\xNN`.
pub(crate) fn restore_escaped(output: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(output.len());
    let mut i = 0;
    while i < output.len() {
        if output[i..].starts_with(b"\\xfe") {
            out.push(b';');
            i += 4;
        } else {
            out.push(if output[i] == 0xfe { b';' } else { output[i] });
            i += 1;
        }
    }
    out
}
