use crate::load_policy::{is_pdf_delimiter, is_pdf_whitespace};
use crate::types::find_last_bytes;

/// qpdf takes the last `startxref` followed by an integer that starts in a
/// file's final 1054 bytes; with recovery off it refuses a file without one.
pub const QPDF_STARTXREF_SEARCH_BYTES: u64 = 1054;

/// qpdf's tokenizer space: PDF whitespace and vertical tab.
fn is_qpdf_space(byte: u8) -> bool {
    is_pdf_whitespace(byte) || byte == 0x0b
}

/// What ends a qpdf token: a space or a PDF delimiter.
fn is_qpdf_delimiter(byte: u8) -> bool {
    is_qpdf_space(byte) || is_pdf_delimiter(byte)
}

/// The token qpdf reads at `at`, after spaces and `%` comments, when it is
/// an integer: an optional sign, digits, then the end of the input or a
/// delimiter. `Some(None)` is an integer no offset can be, such as `-1`.
fn qpdf_integer(bytes: &[u8], mut at: usize) -> Option<Option<u64>> {
    loop {
        match bytes.get(at) {
            Some(byte) if is_qpdf_space(*byte) => at += 1,
            Some(b'%') => {
                while bytes
                    .get(at)
                    .is_some_and(|byte| !matches!(byte, b'\r' | b'\n'))
                {
                    at += 1;
                }
            }
            _ => break,
        }
    }
    let negative = bytes.get(at) == Some(&b'-');
    if matches!(bytes.get(at), Some(b'+' | b'-')) {
        at += 1;
    }
    let digits = bytes[at.min(bytes.len())..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let end = at + digits;
    if digits == 0 || bytes.get(end).is_some_and(|byte| !is_qpdf_delimiter(*byte)) {
        return None;
    }
    let value = std::str::from_utf8(&bytes[at..end])
        .ok()?
        .parse::<u64>()
        .ok();
    Some(value.filter(|_| !negative))
}

/// The terminal cross-reference offset qpdf's locator reads, from `tail`,
/// the file's bytes from `tail_start` to its end at `file_len`: the last
/// `startxref` in the final 1054 bytes that qpdf's tokenizer reads as that
/// word followed by an integer. Every append, of any size, extends this
/// revision: qpdf reads appended files without recovery, and the indexed
/// reader takes the same `startxref` only here. An integer no offset can be
/// stops the search, as it makes qpdf refuse the file.
pub fn qpdf_terminal_xref(tail: &[u8], tail_start: u64, file_len: u64) -> Option<u64> {
    let window = usize::try_from(
        file_len
            .saturating_sub(QPDF_STARTXREF_SEARCH_BYTES)
            .saturating_sub(tail_start),
    )
    .ok()?
    .min(tail.len());
    let mut end = tail.len();
    while let Some(at) = find_last_bytes(&tail[window..end], b"startxref") {
        let at = window + at;
        let after = at + b"startxref".len();
        let word_ends = tail.get(after).is_none_or(|byte| is_qpdf_delimiter(*byte));
        if let Some(offset) = qpdf_integer(tail, after).filter(|_| word_ends) {
            return offset;
        }
        end = after - 1;
    }
    None
}
